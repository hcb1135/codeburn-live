use std::cmp::Ordering;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::types::{UpdateStatus, APP_VERSION};
use crate::win_util::{home_dir, to_wide};

/// 编译期默认更新源（构建前可通过 CODEBURN_GITHUB_REPO / CODEBURN_UPDATE_URL 覆盖，否则内置默认指向 hcb1135/codeburn-live）
const COMPILE_TIME_UPDATE_URL: Option<&str> = option_env!("CODEBURN_UPDATE_URL");
const COMPILE_TIME_GITHUB_REPO: Option<&str> = option_env!("CODEBURN_GITHUB_REPO");
const DEFAULT_GITHUB_REPO: &str = "hcb1135/codeburn-live";
const MAX_MANIFEST_BYTES: usize = 512 * 1024;
const MAX_INSTALLER_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseManifest {
    pub version: String,
    #[allow(dead_code)]
    #[serde(default)]
    pub file_name: String,
    pub url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    #[allow(dead_code)]
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubReleaseApi {
    tag_name: Option<String>,
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdaterConfigFile {
    update_url: Option<String>,
    github_repo: Option<String>,
    auto_check: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct UpdaterSettings {
    pub feed_url: Option<String>,
    pub auto_check: bool,
}

/// 持久化更新器状态（~/.cache/codeburn/updater-state.json）：
/// - last_check_at_ms: 上次成功检查更新的墙钟时间戳（用于休眠唤醒补检判断）
/// - last_notified_version: 已弹过系统托盘气泡的版本（杜绝每 6 小时重复打扰）
/// - skipped_version: 用户主动跳过的版本（后台静默跳过，手动点“检查软件更新”仍可正常发现）
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterState {
    #[serde(default)]
    pub last_check_at_ms: i64,
    #[serde(default)]
    pub last_notified_version: Option<String>,
    #[serde(default)]
    pub skipped_version: Option<String>,
}

fn updater_state_path() -> PathBuf {
    home_dir().join(".cache").join("codeburn").join("updater-state.json")
}

pub fn load_updater_state() -> UpdaterState {
    let path = updater_state_path();
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<UpdaterState>(&b).ok())
        .unwrap_or_default()
}

pub fn save_updater_state(state: &UpdaterState) {
    let path = updater_state_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(state) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub fn is_version_skipped(state: &UpdaterState, version: &str) -> bool {
    state
        .skipped_version
        .as_deref()
        .is_some_and(|s| compare_semver(s, version) == Ordering::Equal)
}

pub fn should_notify_version(state: &UpdaterState, version: &str) -> bool {
    !state
        .last_notified_version
        .as_deref()
        .is_some_and(|s| compare_semver(s, version) == Ordering::Equal)
}

/// 后台自动检查更新的常规退避间隔（秒）：
/// - 正常/成功后：6 小时常规轮询
/// - 启动或瞬时断网失败：1 分钟 -> 5 分钟 -> 15 分钟有限退避重试，第 4 次起回归 6 小时周期
pub fn next_auto_update_delay_secs(consecutive_failures: u32) -> u64 {
    match consecutive_failures {
        0 => 6 * 3600,
        1 => 60,
        2 => 5 * 60,
        3 => 15 * 60,
        _ => 6 * 3600,
    }
}

/// 解析更新源配置：环境变量 > ~/.config/codeburn/updater.json > 编译期默认配置
pub fn load_updater_settings() -> UpdaterSettings {
    let mut auto_check = true;
    let mut cfg_source: Option<String> = None;

    let cfg_path = home_dir().join(".config").join("codeburn").join("updater.json");
    if let Ok(bytes) = fs::read(&cfg_path) {
        if let Ok(cfg) = serde_json::from_slice::<UpdaterConfigFile>(&bytes) {
            if let Some(ac) = cfg.auto_check {
                auto_check = ac;
            }
            cfg_source = cfg
                .update_url
                .or(cfg.github_repo)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
    }

    let env_source = std::env::var("CODEBURN_UPDATE_URL")
        .ok()
        .or_else(|| std::env::var("CODEBURN_GITHUB_REPO").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let compile_source = COMPILE_TIME_UPDATE_URL
        .or(COMPILE_TIME_GITHUB_REPO)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let raw = env_source
        .or(cfg_source)
        .or(compile_source)
        .or_else(|| Some(DEFAULT_GITHUB_REPO.to_string()));

    UpdaterSettings {
        feed_url: raw.map(|u| normalize_manifest_url(&u)),
        auto_check,
    }
}

/// 自动将 GitHub 仓库简写/主页链接规范化为 GitHub Releases 永久直链：
/// - "owner/repo" -> "https://github.com/owner/repo/releases/latest/download/latest.json"
/// - "https://github.com/owner/repo[.git][/releases]" -> 同上
/// - 完整 .json / GitHub API URL -> 原样保留
pub fn normalize_manifest_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.ends_with(".json") || trimmed.ends_with("/releases/latest") || trimmed.ends_with("/api/latest") {
        return trimmed.to_string();
    }

    // 1. 仓库简写形式 "owner/repo"
    if !trimmed.contains("://") {
        let cleaned = trimmed.trim_start_matches('/').trim_end_matches(".git");
        let parts: Vec<&str> = cleaned.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() == 2 {
            return format!(
                "https://github.com/{}/{}/releases/latest/download/latest.json",
                parts[0], parts[1]
            );
        }
    }

    // 2. GitHub 仓库主页链接 "https://github.com/owner/repo"（可带 .git 或 /releases）
    if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() == 2 || (parts.len() == 3 && parts[2].eq_ignore_ascii_case("releases")) {
            let repo = parts[1].trim_end_matches(".git");
            return format!(
                "https://github.com/{}/{}/releases/latest/download/latest.json",
                parts[0], repo
            );
        }
    }

    format!("{trimmed}/latest.json")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrl {
    is_https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_allowed_url(raw: &str) -> Result<ParsedUrl, String> {
    let trimmed = raw.trim();
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("仅支持 HTTPS 更新地址".into());
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err("更新地址缺少主机名".into());
    }

    let (host, port) = if let Some(colon) = authority.rfind(':') {
        let p_str = &authority[colon + 1..];
        if let Ok(p) = p_str.parse::<u16>() {
            (authority[..colon].to_string(), p)
        } else {
            (authority.to_string(), if is_https { 443 } else { 80 })
        }
    } else {
        (authority.to_string(), if is_https { 443 } else { 80 })
    };

    // 安全约束：仅允许 HTTPS 或本机回环 HTTP（用于本地联调与自动化测试）
    let is_loopback = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1";
    if !is_https && !is_loopback {
        return Err("出于安全考虑，远端更新源必须使用 HTTPS".into());
    }

    Ok(ParsedUrl {
        is_https,
        host,
        port,
        path_and_query,
    })
}

/// 语义版本号比较（支持 v 前缀与 2~4 段数字）
pub fn compare_semver(a: &str, b: &str) -> Ordering {
    let parse = |s: &str| -> Vec<u64> {
        let core = s.trim().trim_start_matches(['v', 'V']);
        let main = core.split(['-', '+']).next().unwrap_or(core);
        main.split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let va = parse(a);
    let vb = parse(b);
    let len = va.len().max(vb.len());
    for i in 0..len {
        let na = *va.get(i).unwrap_or(&0);
        let nb = *vb.get(i).unwrap_or(&0);
        match na.cmp(&nb) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    Ordering::Equal
}

/// RAII WinHTTP 句柄守卫，确保任意错误分支零句柄泄漏
struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn open_http_request(url: &str) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u64), String> {
    let parsed = parse_allowed_url(url)?;
    let agent = to_wide(&format!("CodeBurn-Live/{APP_VERSION}"));
    let host_w = to_wide(&parsed.host);
    let verb_w = to_wide("GET");
    let path_w = to_wide(&parsed.path_and_query);

    unsafe {
        let mut h_sess = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h_sess.is_null() {
            h_sess = WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
        }
        if h_sess.is_null() {
            return Err("初始化 WinHTTP 失败".into());
        }
        let sess = WinHttpHandle(h_sess);
        let _ = WinHttpSetTimeouts(sess.0, 8_000, 8_000, 15_000, 30_000);

        let h_conn = WinHttpConnect(sess.0, PCWSTR(host_w.as_ptr()), parsed.port, 0);
        if h_conn.is_null() {
            return Err(format!("无法连接更新服务器 {}", parsed.host));
        }
        let conn = WinHttpHandle(h_conn);

        let flags = if parsed.is_https {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let h_req = WinHttpOpenRequest(
            conn.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if h_req.is_null() {
            return Err("创建 HTTP 请求失败".into());
        }
        let req = WinHttpHandle(h_req);
        // 显式允许安全重定向（GitHub Releases /releases/latest/download/* 会 302 跳转至 CDN），并禁止 HTTPS 降级到 HTTP
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        let _ = WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy.to_ne_bytes()),
        );

        WinHttpSendRequest(req.0, None, None, 0, 0, 0)
            .map_err(|e| format!("发送更新请求失败: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|e| format!("接收更新响应失败: {e}"))?;

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("读取 HTTP 状态码失败: {e}"))?;

        if status_code != 200 {
            return Err(format!("更新服务器返回 HTTP {status_code}"));
        }

        let mut content_len: u32 = 0;
        let mut cl_size = std::mem::size_of::<u32>() as u32;
        let total_size = if WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut content_len as *mut u32 as *mut c_void),
            &mut cl_size,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            content_len as u64
        } else {
            0
        };

        Ok((sess, conn, req, total_size))
    }
}

/// 从远端 manifest 检查新版本（使用 Windows 原生 WinHTTP，零常驻内存）
pub fn check_for_update_from_url(feed_url: &str, current_version: &str) -> UpdateStatus {
    let (_sess, _conn, req, _) = match open_http_request(feed_url) {
        Ok(r) => r,
        Err(e) => return UpdateStatus::Error(e),
    };

    let mut body = Vec::with_capacity(2048);
    let mut chunk = [0u8; 8192];
    unsafe {
        loop {
            let mut read: u32 = 0;
            if let Err(e) = WinHttpReadData(
                req.0,
                chunk.as_mut_ptr() as *mut c_void,
                chunk.len() as u32,
                &mut read,
            ) {
                return UpdateStatus::Error(format!("读取版本清单失败: {e}"));
            }
            if read == 0 {
                break;
            }
            if body.len() + (read as usize) > MAX_MANIFEST_BYTES {
                return UpdateStatus::Error("版本清单体积超限".into());
            }
            body.extend_from_slice(&chunk[..read as usize]);
        }
    }

    let manifest = match parse_release_manifest(&body) {
        Ok(m) => m,
        Err(status) => return status,
    };

    if manifest.version.trim().is_empty() || manifest.url.trim().is_empty() {
        return UpdateStatus::Error("版本清单缺少 version 或 url 字段".into());
    }
    if let Err(e) = parse_allowed_url(&manifest.url) {
        return UpdateStatus::Error(e);
    }

    if compare_semver(&manifest.version, current_version) == Ordering::Greater {
        UpdateStatus::Available {
            version: manifest.version.trim().trim_start_matches(['v', 'V']).to_string(),
            url: manifest.url,
            sha256: manifest.sha256.trim().to_ascii_lowercase(),
            size: manifest.size,
            notes: manifest.notes,
        }
    } else {
        UpdateStatus::UpToDate
    }
}

/// 兼容解析：1) 标准 latest.json；2) GitHub Releases REST API `/releases/latest` 响应
fn parse_release_manifest(body: &[u8]) -> Result<ReleaseManifest, UpdateStatus> {
    if let Ok(m) = serde_json::from_slice::<ReleaseManifest>(body) {
        if !m.version.trim().is_empty() && !m.url.trim().is_empty() {
            return Ok(m);
        }
    }

    if let Ok(gh) = serde_json::from_slice::<GitHubReleaseApi>(body) {
        if let Some(tag) = gh.tag_name.filter(|s| !s.trim().is_empty()) {
            let asset = gh
                .assets
                .iter()
                .find(|a| a.name.starts_with("CodeBurn-Setup-") && a.name.ends_with(".exe"))
                .or_else(|| gh.assets.iter().find(|a| a.name.ends_with(".exe")));
            if let Some(a) = asset {
                let sha = a
                    .digest
                    .as_deref()
                    .and_then(|d| d.strip_prefix("sha256:").or(Some(d)))
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                return Ok(ReleaseManifest {
                    version: tag.trim().trim_start_matches(['v', 'V']).to_string(),
                    file_name: a.name.clone(),
                    url: a.browser_download_url.clone(),
                    sha256: sha,
                    size: a.size,
                    published_at: String::new(),
                    notes: gh.body.unwrap_or_default(),
                });
            }
        }
    }

    Err(UpdateStatus::Error("解析版本清单 JSON 失败".into()))
}

pub fn check_for_update() -> UpdateStatus {
    let settings = load_updater_settings();
    let Some(url) = settings.feed_url else {
        return UpdateStatus::NotConfigured;
    };
    check_for_update_from_url(&url, APP_VERSION)
}

/// 流式下载安装包到 %TEMP%\CodeBurn-Update\ 并同步计算 SHA-256 校验完整性
pub fn download_and_verify_installer<F>(
    version: &str,
    url: &str,
    expected_sha256: &str,
    expected_size: u64,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(u8),
{
    let parsed_dl = parse_allowed_url(url)?;
    let expected_norm = expected_sha256.trim().to_ascii_lowercase();
    let is_loopback = parsed_dl.host.eq_ignore_ascii_case("localhost") || parsed_dl.host == "127.0.0.1";
    let valid_sha_hex = expected_norm.len() == 64 && expected_norm.chars().all(|c| c.is_ascii_hexdigit());
    if !is_loopback && !valid_sha_hex {
        return Err("版本清单缺少有效 SHA-256 校验值，已拒绝下载".into());
    }

    let (_sess, _conn, req, header_len) = open_http_request(url)?;
    let total = if header_len > 0 { header_len } else { expected_size };
    if total > MAX_INSTALLER_BYTES {
        return Err("安装包体积超出安全限制".into());
    }

    let safe_ver: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let safe_ver = if safe_ver.is_empty() { "latest".to_string() } else { safe_ver };

    let dir = std::env::temp_dir().join("CodeBurn-Update");
    fs::create_dir_all(&dir).map_err(|e| format!("创建临时下载目录失败: {e}"))?;
    let part_path = dir.join(format!("CodeBurn-Setup-{safe_ver}.exe.part"));
    let final_path = dir.join(format!("CodeBurn-Setup-{safe_ver}.exe"));
    let _ = fs::remove_file(&part_path);

    let mut file = File::create(&part_path).map_err(|e| format!("创建临时安装包失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_pct: u8 = 0;
    on_progress(0);

    let mut buf = vec![0u8; 32 * 1024];
    let read_res: Result<(), String> = unsafe {
        loop {
            let mut read: u32 = 0;
            if let Err(e) = WinHttpReadData(
                req.0,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut read,
            ) {
                break Err(format!("下载安装包中断: {e}"));
            }
            if read == 0 {
                break Ok(());
            }
            let slice = &buf[..read as usize];
            downloaded += read as u64;
            if downloaded > MAX_INSTALLER_BYTES {
                break Err("下载体积超出安全限制".into());
            }
            if let Err(e) = file.write_all(slice) {
                break Err(format!("写入临时安装包失败: {e}"));
            }
            hasher.update(slice);
            if total > 0 {
                let pct = ((downloaded.saturating_mul(100)) / total).min(100) as u8;
                if pct >= last_pct.saturating_add(2) || pct == 100 {
                    last_pct = pct;
                    on_progress(pct);
                }
            }
        }
    };

    if let Err(e) = read_res {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(e);
    }
    if let Err(e) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(format!("落盘失败: {e}"));
    }
    drop(file);

    if downloaded == 0 {
        let _ = fs::remove_file(&part_path);
        return Err("下载的安装包为空".into());
    }

    let actual_sha = hasher.finalize_hex();
    if !expected_norm.is_empty() && actual_sha != expected_norm {
        let _ = fs::remove_file(&part_path);
        return Err("SHA-256 校验失败，已自动删除损坏的安装包".into());
    }

    let _ = fs::remove_file(&final_path);
    fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        format!("保存安装包失败: {e}")
    })?;
    on_progress(100);
    Ok(final_path)
}

/// 零依赖标准 FIPS 180-4 SHA-256 流式实现
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64).wrapping_mul(8));
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{word:08x}");
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            Sha256::new().finalize_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            h.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut h2 = Sha256::new();
        h2.update(b"abcdbcdecdefdefgefghfghighijhijk");
        h2.update(b"ijkljklmklmnlmnomnopnopq");
        assert_eq!(
            h2.finalize_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn semver_ordering_handles_prefixes_and_segments() {
        assert_eq!(compare_semver("1.0.2", "1.0.1"), Ordering::Greater);
        assert_eq!(compare_semver("v1.10.0", "1.2.9"), Ordering::Greater);
        assert_eq!(compare_semver("1.0.1", "v1.0.1"), Ordering::Equal);
        assert_eq!(compare_semver("1.0.0", "1.0.1"), Ordering::Less);
        assert_eq!(compare_semver("2.0", "1.9.9"), Ordering::Greater);
    }

    #[test]
    fn falls_back_to_builtin_default_github_repo() {
        assert_eq!(
            normalize_manifest_url(DEFAULT_GITHUB_REPO),
            "https://github.com/hcb1135/codeburn-live/releases/latest/download/latest.json"
        );
    }

    #[test]
    fn normalizes_github_repo_and_enforces_https() {
        assert_eq!(
            normalize_manifest_url("myname/codeburn-live"),
            "https://github.com/myname/codeburn-live/releases/latest/download/latest.json"
        );
        assert_eq!(
            normalize_manifest_url("https://github.com/myname/codeburn-live"),
            "https://github.com/myname/codeburn-live/releases/latest/download/latest.json"
        );
        assert_eq!(
            normalize_manifest_url("https://github.com/myname/codeburn-live.git"),
            "https://github.com/myname/codeburn-live/releases/latest/download/latest.json"
        );
        assert_eq!(
            normalize_manifest_url("https://github.com/myname/codeburn-live/releases"),
            "https://github.com/myname/codeburn-live/releases/latest/download/latest.json"
        );
        assert_eq!(
            normalize_manifest_url("https://api.github.com/repos/myname/codeburn-live/releases/latest"),
            "https://api.github.com/repos/myname/codeburn-live/releases/latest"
        );
        assert!(parse_allowed_url("https://github.com/myname/codeburn-live/releases/latest/download/latest.json").is_ok());
        assert!(parse_allowed_url("http://127.0.0.1:8080/latest.json").is_ok());
        assert!(parse_allowed_url("http://evil.example.com/latest.json").is_err());
    }

    #[test]
    fn parses_github_release_api_fallback_payload() {
        let raw = br#"{
          "tag_name": "v1.2.0",
          "body": "GitHub Release Notes",
          "assets": [
            {
              "name": "CodeBurn-Setup-1.2.0.exe",
              "browser_download_url": "https://github.com/acme/codeburn/releases/download/v1.2.0/CodeBurn-Setup-1.2.0.exe",
              "size": 5720185,
              "digest": "sha256:ABCDEF0123456789"
            }
          ]
        }"#;
        let m = parse_release_manifest(raw).expect("parse github release api");
        assert_eq!(m.version, "1.2.0");
        assert_eq!(m.sha256, "abcdef0123456789");
        assert_eq!(m.size, 5720185);
        assert!(m.url.ends_with("CodeBurn-Setup-1.2.0.exe"));
    }

    #[test]
    fn winhttp_end_to_end_github_302_redirect_and_sha256_verification() {
        let payload = b"CodeBurn Fake Installer Payload 1234567890!".to_vec();
        let mut hasher = Sha256::new();
        hasher.update(&payload);
        let good_sha = hasher.finalize_hex();

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind localhost");
        let port = listener.local_addr().unwrap().port();
        let payload_clone = payload.clone();
        let sha_clone = good_sha.clone();

        // 模拟 GitHub Releases 真实 302 跳转链：
        // /releases/latest/download/latest.json -> 302 -> /cdn/latest.json
        // /releases/download/v9.9.9/CodeBurn-Setup-9.9.9.exe -> 302 -> /cdn/setup.exe
        let srv = std::thread::spawn(move || {
            for _ in 0..6 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut req_buf = [0u8; 1024];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                if req_str.starts_with("GET /releases/latest/download/latest.json") {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/cdn/latest.json\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if req_str.starts_with("GET /cdn/latest.json") {
                    let body = format!(
                        r#"{{"version":"9.9.9","fileName":"CodeBurn-Setup-9.9.9.exe","url":"http://127.0.0.1:{port}/releases/download/v9.9.9/CodeBurn-Setup-9.9.9.exe","sha256":"{sha_clone}","size":{},"notes":"GitHub 302 test"}}"#,
                        payload_clone.len()
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if req_str.starts_with("GET /releases/download/v9.9.9/CodeBurn-Setup-9.9.9.exe") {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/cdn/setup.exe\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload_clone.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&payload_clone);
                }
            }
        });

        let feed = format!("http://127.0.0.1:{port}/releases/latest/download/latest.json");
        let st = check_for_update_from_url(&feed, "1.0.2");
        let (ver, url, sha, size) = match st {
            UpdateStatus::Available { version, url, sha256, size, .. } => (version, url, sha256, size),
            other => panic!("expected Available, got {other:?}"),
        };
        assert_eq!(ver, "9.9.9");
        assert_eq!(sha, good_sha);

        // 1. 跨 302 跳转下载 + 正确 SHA-256 校验通过
        let mut saw_100 = false;
        let path = download_and_verify_installer(&ver, &url, &sha, size, |p| {
            if p == 100 { saw_100 = true; }
        })
        .expect("verified download through 302");
        assert!(saw_100);
        assert_eq!(fs::read(&path).unwrap(), payload);
        let _ = fs::remove_file(&path);

        // 2. 篡改 SHA-256 必须拒绝并删除损坏文件
        let bad = download_and_verify_installer(&ver, &url, "0000000000000000000000000000000000000000000000000000000000000000", size, |_| {});
        assert!(bad.is_err());

        let _ = srv.join();
    }

    #[test]
    fn updater_state_deduplicates_notifications_and_skips_versions() {
        let mut st = UpdaterState::default();
        assert!(should_notify_version(&st, "1.1.0"));
        assert!(!is_version_skipped(&st, "1.1.0"));

        st.last_notified_version = Some("v1.1.0".into());
        assert!(!should_notify_version(&st, "1.1.0"));
        assert!(should_notify_version(&st, "1.1.1"));

        st.skipped_version = Some("1.1.0".into());
        assert!(is_version_skipped(&st, "v1.1.0"));
        assert!(!is_version_skipped(&st, "1.1.1"));
    }

    #[test]
    fn updater_retry_backoff_and_remote_sha256_enforcement() {
        assert_eq!(next_auto_update_delay_secs(0), 6 * 3600);
        assert_eq!(next_auto_update_delay_secs(1), 60);
        assert_eq!(next_auto_update_delay_secs(2), 300);
        assert_eq!(next_auto_update_delay_secs(3), 900);
        assert_eq!(next_auto_update_delay_secs(4), 6 * 3600);

        // 远端 HTTPS 下载缺少有效 64 位 SHA-256 必须直接拒绝
        let err = download_and_verify_installer(
            "1.2.0",
            "https://github.com/hcb1135/codeburn-live/releases/download/v1.2.0/CodeBurn-Setup-1.2.0.exe",
            "",
            1024,
            |_| {},
        );
        assert!(err.is_err());
    }
}
