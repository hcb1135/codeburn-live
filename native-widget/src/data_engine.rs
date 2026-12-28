use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use chrono::{Datelike, Duration, Local, NaiveDate};
use serde_json::Value;

use crate::types::{now_hms, OverviewSnapshot, Period, PricingRefreshResult, TopModel};
use crate::win_util::{home_dir, open_url_in_browser};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 定位 node.exe 与 bundled/workspace CLI 入口，实现零常驻 Node 内存的按需短生命周期调用
pub struct CliLocator {
    pub node_exe: PathBuf,
    pub cli_entry: PathBuf,
}

impl CliLocator {
    pub fn discover() -> Option<Self> {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));

        // 1. 定位 CLI 入口（优先环境变量覆盖，其次安装目录 resources/cli 与仓库 dist/cli.js）
        let mut cli_candidates = Vec::new();
        if let Ok(env_cli) = std::env::var("CODEBURN_CLI_PATH") {
            let trimmed = env_cli.trim();
            if !trimmed.is_empty() {
                cli_candidates.push(PathBuf::from(trimmed));
            }
        }
        cli_candidates.extend([
            exe_dir.join("resources").join("cli").join("dist").join("cli.js"),
            exe_dir.join("resources").join("cli").join("dist").join("launch.js"),
            exe_dir.join("..").join("..").join("..").join("dist").join("cli.js"),
            exe_dir.join("..").join("..").join("dist").join("cli.js"),
        ]);
        if let Ok(cwd) = std::env::current_dir() {
            cli_candidates.push(cwd.join("dist").join("cli.js"));
        }
        let cli_entry = cli_candidates.into_iter().find(|p| p.is_file())?;

        // 2. 定位 Node 运行时（优先环境变量覆盖 -> 随包内置 resources/node/node.exe -> 系统 PATH / 默认路径）
        let node_exe = resolve_node_exe(
            &exe_dir,
            std::env::var_os("CODEBURN_NODE_PATH").as_deref(),
            std::env::var_os("PATH").as_deref(),
        )?;

        Some(Self { node_exe, cli_entry })
    }
}

fn resolve_node_exe(
    exe_dir: &Path,
    env_override: Option<&std::ffi::OsStr>,
    path_env: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let mut node_candidates = Vec::new();
    if let Some(raw) = env_override {
        let s = raw.to_string_lossy();
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            node_candidates.push(PathBuf::from(trimmed));
        }
    }
    node_candidates.push(exe_dir.join("resources").join("node").join("node.exe"));
    node_candidates.push(exe_dir.join("node.exe"));
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            let p = dir.join("node.exe");
            if p.is_file() {
                node_candidates.push(p);
                break;
            }
        }
    }
    node_candidates.push(PathBuf::from(r"C:\Program Files\nodejs\node.exe"));
    node_candidates.push(PathBuf::from(r"C:\Program Files (x86)\nodejs\node.exe"));
    node_candidates.into_iter().find(|p| p.is_file())
}

/// 启动秒开：直接用纯 Rust 读取 ~/.cache/codeburn/daily-cache.v*.json 与 status-snapshot.*.json（< 5ms，读完即释放，0 堆常驻）
pub fn load_instant_cache_overview(period: Period) -> Option<OverviewSnapshot> {
    let cache_dir = home_dir().join(".cache").join("codeburn");
    if !cache_dir.is_dir() {
        return None;
    }

    // 若是“今日”，先找匹配当天日期的最新 status-snapshot.*.json（包含今日最新未归档数据）
    let today = Local::now().date_naive();
    let today_str = today.format("%Y-%m-%d").to_string();

    if period == Period::Today {
        if let Some(snap) = load_latest_today_snapshot(&cache_dir, &today_str) {
            return Some(snap);
        }
    }

    // 回退 / 历史周期：读取最高版本 daily-cache.v*.json
    let mut best_daily: Option<(u32, PathBuf)> = None;
    if let Ok(rd) = fs::read_dir(&cache_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(rest) = name.strip_prefix("daily-cache.v").and_then(|s| s.strip_suffix(".json")) {
                if let Ok(ver) = rest.parse::<u32>() {
                    if best_daily.as_ref().map(|(bv, _)| ver > *bv).unwrap_or(true) {
                        best_daily = Some((ver, entry.path()));
                    }
                }
            }
        }
    }
    let (_, daily_path) = best_daily?;
    let bytes = fs::read(&daily_path).ok()?;
    let root: Value = serde_json::from_slice(&bytes).ok()?;
    let days = root.get("days")?.as_array()?;

    let week_start = today - Duration::days(6);
    let month_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);

    let mut snap = OverviewSnapshot {
        period: Some(period),
        from_cache_only: true,
        synced_at_hms: Some(now_hms()),
        ..Default::default()
    };
    let mut models_map: HashMap<String, TopModel> = HashMap::new();

    for day in days {
        let Some(date_s) = day.get("date").and_then(|v| v.as_str()) else { continue };
        let Ok(d) = NaiveDate::parse_from_str(date_s, "%Y-%m-%d") else { continue };
        let include = match period {
            Period::Today => d == today,
            Period::Week => d >= week_start && d <= today,
            Period::Month => d >= month_start && d <= today,
            Period::All => true,
        };
        if !include {
            continue;
        }
        snap.cost += day.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0);
        snap.calls += day.get("calls").and_then(|v| v.as_u64()).unwrap_or(0);
        snap.input_tokens += day.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
        snap.output_tokens += day.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
        snap.cache_read_tokens += day.get("cacheReadTokens").and_then(|v| v.as_u64()).unwrap_or(0);
        snap.cache_write_tokens += day.get("cacheWriteTokens").and_then(|v| v.as_u64()).unwrap_or(0);

        if let Some(mobj) = day.get("models").and_then(|v| v.as_object()) {
            for (mname, mv) in mobj {
                let entry = models_map.entry(mname.clone()).or_insert_with(|| TopModel {
                    name: mname.clone(),
                    ..Default::default()
                });
                entry.calls += mv.get("calls").and_then(|v| v.as_u64()).unwrap_or(0);
                entry.cost += mv.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0);
                entry.input_tokens += mv.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
                entry.output_tokens += mv.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
                entry.cache_read_tokens += mv.get("cacheReadTokens").and_then(|v| v.as_u64()).unwrap_or(0);
                entry.cache_write_tokens += mv.get("cacheWriteTokens").and_then(|v| v.as_u64()).unwrap_or(0);
            }
        }
    }

    snap.models = models_map.into_values().collect();
    Some(snap)
}

fn load_latest_today_snapshot(cache_dir: &Path, today_str: &str) -> Option<OverviewSnapshot> {
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in fs::read_dir(cache_dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("status-snapshot.") && name.ends_with(".json") {
            if let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) {
                candidates.push((mtime, entry.path()));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));

    for (_, path) in candidates.into_iter().take(6) {
        let Ok(raw) = fs::read(&path) else { continue };
        let Ok(val) = serde_json::from_slice::<Value>(&raw) else { continue };
        let payload = val.get("payload").unwrap_or(&val);
        let label = payload
            .pointer("/current/label")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !label.contains(today_str) {
            continue;
        }
        if let Some(mut snap) = parse_menubar_payload_value(payload, Period::Today) {
            snap.from_cache_only = true;
            return Some(snap);
        }
    }
    None
}

/// 按需短生命周期调用 CLI 获取权威统计数据（调用完 Node 立即退出，常驻内存 0 MB）
pub fn fetch_overview_oneshot(period: Period) -> Result<OverviewSnapshot, String> {
    let loc = CliLocator::discover().ok_or_else(|| "未找到 CodeBurn CLI 或 Node.js 运行时".to_string())?;
    let output = Command::new(&loc.node_exe)
        .args([
            loc.cli_entry.to_string_lossy().as_ref(),
            "status",
            "--format",
            "menubar-json",
            "--period",
            period.cli_arg(),
            "--no-timeline",
            "--no-optimize",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("启动统计命令失败: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("统计命令退出码 {}", output.status.code().unwrap_or(-1))
        } else {
            err
        });
    }

    let val: Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("解析统计结果失败: {e}"))?;
    parse_menubar_payload_value(&val, period).ok_or_else(|| "统计数据为空".to_string())
}

pub fn parse_menubar_payload_value(val: &Value, period: Period) -> Option<OverviewSnapshot> {
    let cur = val.get("current")?;
    let mut models = Vec::new();
    let model_arr = cur
        .get("topModels")
        .and_then(|v| v.as_array())
        .or_else(|| val.get("topModels").and_then(|v| v.as_array()))
        .or_else(|| cur.get("models").and_then(|v| v.as_array()));
    if let Some(arr) = model_arr {
        for m in arr {
            let Some(name) = m.get("name").and_then(|v| v.as_str()) else { continue };
            models.push(TopModel {
                name: name.to_string(),
                calls: m.get("calls").and_then(|v| v.as_u64()).unwrap_or(0),
                cost: m.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0),
                input_tokens: m.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0),
                output_tokens: m.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0),
                cache_read_tokens: m.get("cacheReadTokens").and_then(|v| v.as_u64()).unwrap_or(0),
                cache_write_tokens: m.get("cacheWriteTokens").and_then(|v| v.as_u64()).unwrap_or(0),
            });
        }
    }

    let hydrating = val
        .pointer("/hydration/complete")
        .and_then(|v| v.as_bool())
        .map(|complete| !complete)
        .unwrap_or(false);

    Some(OverviewSnapshot {
        period: Some(period),
        cost: cur.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0),
        calls: cur.get("calls").and_then(|v| v.as_u64()).unwrap_or(0),
        input_tokens: cur.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0),
        output_tokens: cur.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0),
        cache_read_tokens: cur.get("cacheReadTokens").and_then(|v| v.as_u64()).unwrap_or(0),
        cache_write_tokens: cur.get("cacheWriteTokens").and_then(|v| v.as_u64()).unwrap_or(0),
        models,
        hydrating,
        synced_at_hms: Some(now_hms()),
        from_cache_only: false,
    })
}

/// 一键在线刷新多源模型价格（复用 4 源在线价格引擎）
pub fn run_pricing_refresh() -> PricingRefreshResult {
    let Some(loc) = CliLocator::discover() else {
        return PricingRefreshResult {
            ok: false,
            summary: "未找到 CLI，无法刷新价格".to_string(),
        };
    };
    let output = match Command::new(&loc.node_exe)
        .args([
            loc.cli_entry.to_string_lossy().as_ref(),
            "pricing-refresh",
            "--format",
            "json",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            return PricingRefreshResult {
                ok: false,
                summary: format!("价格更新失败: {e}"),
            };
        }
    };

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return PricingRefreshResult {
            ok: false,
            summary: if err.is_empty() {
                "价格更新失败".to_string()
            } else {
                format!("价格更新失败: {err}")
            },
        };
    }

    if let Ok(val) = serde_json::from_slice::<Value>(&output.stdout) {
        let primary = val.get("primaryCount").and_then(|v| v.as_u64()).unwrap_or(0);
        let fallback = val.get("fallbackCount").and_then(|v| v.as_u64()).unwrap_or(0);
        let sources: Vec<String> = val
            .get("sources")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let src_label = if sources.is_empty() {
            String::new()
        } else {
            format!("（{}）", sources.join("/"))
        };
        return PricingRefreshResult {
            ok: true,
            summary: format!("价格已更新 · {} 条{}", primary + fallback, src_label),
        };
    }

    PricingRefreshResult {
        ok: true,
        summary: "模型价格已更新".to_string(),
    }
}

/// 按需拉起本地完整数据 Web 面板（默认端口 3847），复用运行中的进程并在退出时清理
pub struct WebDashboardLauncher {
    state: Arc<Mutex<Option<(Child, String)>>>,
}

impl WebDashboardLauncher {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(None)),
        }
    }

    pub fn open_async(&self) {
        let state = self.state.clone();
        std::thread::spawn(move || {
            {
                let mut guard = state.lock().unwrap();
                if let Some((child, url)) = guard.as_mut() {
                    if child.try_wait().ok().flatten().is_none() {
                        open_url_in_browser(url);
                        return;
                    }
                    *guard = None;
                }
            }

            let Some(loc) = CliLocator::discover() else {
                open_url_in_browser("http://127.0.0.1:3847");
                return;
            };

            let Ok(mut child) = Command::new(&loc.node_exe)
                .args([
                    loc.cli_entry.to_string_lossy().as_ref(),
                    "web",
                    "--no-open",
                    "--port",
                    "3847",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            else {
                return;
            };

            let mut found_url: Option<String> = None;
            if let Some(stdout) = child.stdout.take() {
                let reader = BufReader::new(stdout);
                for line in reader.lines().take(40).flatten() {
                    if let Some(idx) = line.find("http://127.0.0.1:") {
                        let tail = &line[idx..];
                        let url = tail.split_whitespace().next().unwrap_or("http://127.0.0.1:3847");
                        found_url = Some(url.trim_end_matches('/').to_string());
                        break;
                    }
                }
            }

            let url = found_url.unwrap_or_else(|| "http://127.0.0.1:3847".to_string());
            open_url_in_browser(&url);
            let mut guard = state.lock().unwrap();
            *guard = Some((child, url));
        });
    }

    pub fn stop(&self) {
        let mut guard = self.state.lock().unwrap();
        if let Some((mut child, _)) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for WebDashboardLauncher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn prefers_bundled_node_over_path_and_system_installs() {
        let tmp = std::env::temp_dir().join(format!(
            "codeburn-node-locator-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let bundled = tmp.join("resources").join("node").join("node.exe");
        let path_dir = tmp.join("fake-path");
        let path_node = path_dir.join("node.exe");
        fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        fs::create_dir_all(&path_dir).unwrap();
        fs::write(&bundled, b"bundled").unwrap();
        fs::write(&path_node, b"path").unwrap();

        let resolved = resolve_node_exe(&tmp, None, Some(path_dir.as_os_str()));
        assert_eq!(resolved.as_deref(), Some(bundled.as_path()));

        // 移除内置 node.exe 后回退到 PATH 中的 node.exe
        let _ = fs::remove_file(&bundled);
        let fallback = resolve_node_exe(&tmp, None, Some(path_dir.as_os_str()));
        assert_eq!(fallback.as_deref(), Some(path_node.as_path()));

        // 环境变量显式覆盖优先级最高
        let overridden = resolve_node_exe(&tmp, Some(OsStr::new(&path_node)), None);
        assert_eq!(overridden.as_deref(), Some(path_node.as_path()));

        let _ = fs::remove_dir_all(&tmp);
    }
}
