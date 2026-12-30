use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Duration, Local, Utc};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::types::{now_epoch_ms, parse_iso_ms, LiveSession, LiveSessionsBlock};
use crate::win_util::{home_dir, is_harness_process_running, snapshot_running_process_names};

pub const LIVE_WINDOW_SECONDS: u64 = 600;
pub const LIVE_GENERATING_WINDOW_SECONDS: u64 = 15;
/// 当客户端进程已退出且会话无持续流式写入时，仅保留极短宽限（兼容 WSL/外部封装实时写入场景）
const EXITED_PROCESS_GRACE_MS: i64 = 5_000;
const TAIL_BYTES: u64 = 128 * 1024;
/// Antigravity 实测增量 protobuf step_payload 约 3.5~4.2 bytes/token，含固定包头 ~450B
const AGY_STREAM_BYTES_PER_TOKEN: f64 = 4.0;
const AGY_STREAM_HEADER_OVERHEAD_BYTES: i64 = 450;
const AGY_STREAM_MIN_DT_MS: i64 = 250;
const AGY_STREAM_STALL_EXPIRY_MS: i64 = 6_000;
const MIN_REASONABLE_TS_MS: i64 = 1_000_000_000_000;

fn clamp_live_tps(tokens: f64, duration_ms: i64) -> Option<f64> {
    if !tokens.is_finite() || tokens <= 0.0 {
        return None;
    }
    if !(250..=600_000).contains(&duration_ms) {
        return None;
    }
    let tps = tokens / (duration_ms as f64 / 1000.0);
    if !tps.is_finite() || tps < 0.5 {
        return None;
    }
    Some((tps.min(2000.0) * 10.0).round() / 10.0)
}

fn system_time_ms(st: SystemTime) -> i64 {
    st.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn file_times_ms(meta: &fs::Metadata) -> (i64, i64) {
    let mtime = meta.modified().map(system_time_ms).unwrap_or(0);
    let birth = meta.created().map(system_time_ms).unwrap_or(mtime);
    (mtime, if birth > 0 { birth } else { mtime })
}

fn read_tail(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size == 0 {
        return Some(String::new());
    }
    let start = size.saturating_sub(max_bytes);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let len = (size - start) as usize;
    let mut buf = vec![0u8; len];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    let text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        if let Some(pos) = text.find('\n') {
            return Some(text[pos + 1..].to_string());
        }
    }
    Some(text)
}

fn read_head(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; max_bytes];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn epoch_ms_to_iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

fn path_basename(p: &str) -> String {
    let norm = p.replace('\\', "/");
    norm.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(p)
        .to_string()
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn workspace_uri_to_project_name(raw_uri: &str) -> Option<String> {
    let trimmed = raw_uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let no_qf = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let stripped = if no_qf.len() >= 7 && no_qf[..7].eq_ignore_ascii_case("file://") {
        &no_qf[7..]
    } else {
        no_qf
    };
    let decoded = percent_decode_utf8(stripped);
    let norm = decoded.replace('\\', "/");
    let seg = norm
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(seg.to_string())
}

fn reported_context_window(model: &str, context_tokens: u64) -> Option<u64> {
    if context_tokens == 0 {
        return None;
    }
    let m = model.to_lowercase();
    let inferred = if m.contains("gemini") {
        if context_tokens > 1_050_000 { 2_000_000 } else { 1_000_000 }
    } else if m.contains("claude")
        || m.contains("opus")
        || m.contains("sonnet")
        || m.contains("haiku")
        || m.contains("fable")
        || m.contains("mythos")
    {
        let is_1m = m.contains("opus-4-8")
            || m.contains("fable-5")
            || m.contains("mythos-5")
            || m.contains("[1m]");
        if is_1m || context_tokens > 220_000 {
            1_000_000
        } else {
            200_000
        }
    } else if m.contains("deepseek") {
        // DeepSeek V4 / Flash 系列为 1M 上下文；老款 V3/chat/reasoner 为 128K
        if m.contains("flash") || m.contains("v4") || context_tokens > 135_000 {
            1_000_000
        } else {
            128_000
        }
    } else if m.contains("glm-") || m.contains("glm4") || m.contains("glm5") {
        if context_tokens > 210_000 { 1_000_000 } else { 200_000 }
    } else if m.contains("gpt-6")
        || m.contains("gpt-5.4")
        || m.contains("gpt-5.5")
        || m.contains("gpt-5.6")
    {
        if context_tokens > 280_000 { 1_000_000 } else { 272_000 }
    } else if m.contains("gpt-5") || m.contains("o3") || m.contains("o4") || m.contains("codex") {
        if context_tokens > 220_000 { 1_000_000 } else { 200_000 }
    } else if m.contains("kimi") || m == "k2" || m == "k3" || m.starts_with("k2-") || m.starts_with("k3-") {
        if context_tokens > 260_000 { 1_000_000 } else { 256_000 }
    } else {
        200_000
    };
    // 通用安全护栏：推测分母绝不小于实测 context_tokens，避免硬截断成假 100%
    let safe_window = if context_tokens > inferred {
        if context_tokens <= 200_000 {
            200_000
        } else if context_tokens <= 1_000_000 {
            1_000_000
        } else {
            2_000_000
        }
    } else {
        inferred
    };
    Some(safe_window)
}

/// 轻量模型显示名规范化（与 src/models.ts 本地定制映射对齐）
fn normalize_display_model(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed {
        "gemini-4-hydrogen" => "Gemini 4 Hydrogen".to_string(),
        "gemini-4-helium" | "gemini-helium" => "Gemini 4 Helium".to_string(),
        "glm-5.4" | "GLM-5.4" | "z-ai/glm-5.4" | "zai/glm-5.4" => "GLM-5.4".to_string(),
        other => other.to_string(),
    }
}

/// 从 Antigravity SQLite `executor_metadata.data` protobuf 提取权威上下文上限（路径 #10.#2.#5，实测为 256000 / 512000 等，仅 ~18KB）
fn parse_agy_executor_context_window(buf: &[u8]) -> Option<u64> {
    fn read_varint(b: &[u8], mut pos: usize) -> Option<(u64, usize)> {
        let mut val: u64 = 0;
        let mut shift: u32 = 0;
        while pos < b.len() {
            let byte = b[pos];
            pos += 1;
            val |= ((byte & 0x7f) as u64) << shift;
            if (byte & 0x80) == 0 {
                return Some((val, pos));
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
        None
    }

    fn find_bytes_field<'a>(b: &'a [u8], target: u64) -> Option<&'a [u8]> {
        let mut off = 0usize;
        while off < b.len() {
            let (tag, next) = read_varint(b, off)?;
            off = next;
            let fn_num = tag >> 3;
            let wt = tag & 7;
            match wt {
                0 => {
                    let (_, next) = read_varint(b, off)?;
                    off = next;
                }
                2 => {
                    let (len, next) = read_varint(b, off)?;
                    off = next;
                    let len = len as usize;
                    if off + len > b.len() {
                        return None;
                    }
                    let slice = &b[off..off + len];
                    off += len;
                    if fn_num == target {
                        return Some(slice);
                    }
                }
                1 => off = off.checked_add(8)?,
                5 => off = off.checked_add(4)?,
                _ => return None,
            }
        }
        None
    }

    fn find_varint_field(b: &[u8], target: u64) -> Option<u64> {
        let mut off = 0usize;
        while off < b.len() {
            let (tag, next) = read_varint(b, off)?;
            off = next;
            let fn_num = tag >> 3;
            let wt = tag & 7;
            match wt {
                0 => {
                    let (v, next) = read_varint(b, off)?;
                    off = next;
                    if fn_num == target {
                        return Some(v);
                    }
                }
                2 => {
                    let (len, next) = read_varint(b, off)?;
                    off = next.checked_add(len as usize)?;
                }
                1 => off = off.checked_add(8)?,
                5 => off = off.checked_add(4)?,
                _ => return None,
            }
        }
        None
    }

    let f10 = find_bytes_field(buf, 10)?;
    let f2 = find_bytes_field(f10, 2)?;
    let limit = find_varint_field(f2, 5)?;
    if (16_000..=10_000_000).contains(&limit) {
        Some(limit)
    } else {
        None
    }
}

/// 从 Antigravity SQLite `trajectory_metadata_blob.data` protobuf 提取当前工作区项目名与 Git 分支
/// - 顶层 #1 (repeated): 工作区元数据（#1.#1 工作区 URI、#1.#2 git 根目录 URI、#1.#4 Git 分支名）
/// - 顶层 #7: 兜底工作区 URI
/// - 顶层 #18: 项目 ID，无工作区会话固定为 `"outside-of-project"`
fn parse_agy_trajectory_workspace(buf: &[u8]) -> (Option<String>, Option<String>) {
    fn read_varint(b: &[u8], mut pos: usize) -> Option<(u64, usize)> {
        let mut val: u64 = 0;
        let mut shift: u32 = 0;
        while pos < b.len() {
            let byte = b[pos];
            pos += 1;
            val |= ((byte & 0x7f) as u64) << shift;
            if (byte & 0x80) == 0 {
                return Some((val, pos));
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
        None
    }

    fn parse_workspace_msg(b: &[u8]) -> (Option<String>, Option<String>) {
        let mut off = 0usize;
        let mut primary_uri: Option<&str> = None;
        let mut git_root_uri: Option<&str> = None;
        let mut branch: Option<String> = None;
        while off < b.len() {
            let Some((tag, next)) = read_varint(b, off) else { break };
            off = next;
            let fn_num = tag >> 3;
            let wt = tag & 7;
            match wt {
                0 => {
                    let Some((_, next)) = read_varint(b, off) else { break };
                    off = next;
                }
                2 => {
                    let Some((len, next)) = read_varint(b, off) else { break };
                    off = next;
                    let len = len as usize;
                    if off + len > b.len() {
                        break;
                    }
                    let slice = &b[off..off + len];
                    off += len;
                    if let Ok(text) = std::str::from_utf8(slice) {
                        let t = text.trim();
                        if !t.is_empty() {
                            match fn_num {
                                1 if primary_uri.is_none() => primary_uri = Some(t),
                                2 if git_root_uri.is_none() => git_root_uri = Some(t),
                                4 if branch.is_none() => branch = Some(t.to_string()),
                                _ => {}
                            }
                        }
                    }
                }
                1 => {
                    let Some(next) = off.checked_add(8) else { break };
                    off = next;
                }
                5 => {
                    let Some(next) = off.checked_add(4) else { break };
                    off = next;
                }
                _ => break,
            }
        }
        let proj = primary_uri
            .and_then(workspace_uri_to_project_name)
            .or_else(|| git_root_uri.and_then(workspace_uri_to_project_name));
        (proj, branch)
    }

    let mut off = 0usize;
    let mut projects: Vec<String> = Vec::new();
    let mut branch: Option<String> = None;
    let mut fallback_uri: Option<String> = None;
    let mut is_outside_of_project = false;

    while off < buf.len() {
        let Some((tag, next)) = read_varint(buf, off) else { break };
        off = next;
        let fn_num = tag >> 3;
        let wt = tag & 7;
        match wt {
            0 => {
                let Some((_, next)) = read_varint(buf, off) else { break };
                off = next;
            }
            2 => {
                let Some((len, next)) = read_varint(buf, off) else { break };
                off = next;
                let len = len as usize;
                if off + len > buf.len() {
                    break;
                }
                let slice = &buf[off..off + len];
                off += len;
                match fn_num {
                    1 => {
                        let (proj, br) = parse_workspace_msg(slice);
                        if let Some(p) = proj {
                            if !projects.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
                                projects.push(p);
                            }
                        }
                        if branch.is_none() && br.is_some() {
                            branch = br;
                        }
                    }
                    7 if fallback_uri.is_none() => {
                        if let Ok(text) = std::str::from_utf8(slice) {
                            if let Some(p) = workspace_uri_to_project_name(text) {
                                fallback_uri = Some(p);
                            }
                        }
                    }
                    18 => {
                        if let Ok(text) = std::str::from_utf8(slice) {
                            if text.trim() == "outside-of-project" {
                                is_outside_of_project = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            1 => {
                let Some(next) = off.checked_add(8) else { break };
                off = next;
            }
            5 => {
                let Some(next) = off.checked_add(4) else { break };
                off = next;
            }
            _ => break,
        }
    }

    let project = if projects.len() == 1 {
        Some(projects.remove(0))
    } else if projects.len() > 1 {
        Some(format!("{} +{}", projects[0], projects.len() - 1))
    } else if fallback_uri.is_some() {
        fallback_uri
    } else if is_outside_of_project {
        Some("无工作区".to_string())
    } else {
        None
    };

    (project, branch)
}

/// 从 Antigravity SQLite steps.metadata protobuf 提取字段时间戳与已提交输出 token（#1 开始时间，#7/#8 结束时间，#9.#3 输出总 token）
#[derive(Debug, Default, Clone, Copy)]
struct AgyStepMetaInfo {
    start_ms: i64,
    end_ms: i64,
    output_tokens: u64,
}

fn parse_agy_step_metadata(buf: &[u8]) -> AgyStepMetaInfo {
    fn read_varint(b: &[u8], mut pos: usize) -> Option<(u64, usize)> {
        let mut val: u64 = 0;
        let mut shift: u32 = 0;
        while pos < b.len() {
            let byte = b[pos];
            pos += 1;
            val |= ((byte & 0x7f) as u64) << shift;
            if (byte & 0x80) == 0 {
                return Some((val, pos));
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
        None
    }

    fn decode_ts_bytes(slice: &[u8]) -> i64 {
        if let Ok(as_text) = std::str::from_utf8(slice) {
            if let Some(ms) = parse_iso_ms(as_text) {
                return ms;
            }
        }
        let mut sub_off = 0usize;
        let mut secs: Option<u64> = None;
        let mut nanos: u64 = 0;
        while sub_off < slice.len() {
            let Some((st, sn)) = read_varint(slice, sub_off) else { break };
            sub_off = sn;
            let fn_num = st >> 3;
            let wt = st & 7;
            match wt {
                0 => {
                    let Some((sv, sn2)) = read_varint(slice, sub_off) else { break };
                    sub_off = sn2;
                    if fn_num == 1 {
                        secs = Some(sv);
                    } else if fn_num == 2 {
                        nanos = sv;
                    }
                }
                2 => {
                    let Some((sl, sn2)) = read_varint(slice, sub_off) else { break };
                    sub_off = sn2.saturating_add(sl as usize);
                }
                1 => sub_off += 8,
                5 => sub_off += 4,
                _ => break,
            }
        }
        if let Some(s) = secs {
            let ms = (s as i64) * 1000 + (nanos as i64) / 1_000_000;
            if ms > 0 {
                return ms;
            }
        }
        0
    }

    fn decode_usage_output_tokens(slice: &[u8]) -> u64 {
        let mut sub_off = 0usize;
        let mut total_out: Option<u64> = None;
        let mut thinking_out: u64 = 0;
        let mut resp_out: u64 = 0;
        while sub_off < slice.len() {
            let Some((st, sn)) = read_varint(slice, sub_off) else { break };
            sub_off = sn;
            let fn_num = st >> 3;
            let wt = st & 7;
            match wt {
                0 => {
                    let Some((sv, sn2)) = read_varint(slice, sub_off) else { break };
                    sub_off = sn2;
                    if fn_num == 3 {
                        total_out = Some(sv);
                    } else if fn_num == 9 {
                        thinking_out = sv;
                    } else if fn_num == 10 {
                        resp_out = sv;
                    }
                }
                2 => {
                    let Some((sl, sn2)) = read_varint(slice, sub_off) else { break };
                    sub_off = sn2.saturating_add(sl as usize);
                }
                1 => sub_off += 8,
                5 => sub_off += 4,
                _ => break,
            }
        }
        total_out.unwrap_or_else(|| thinking_out.saturating_add(resp_out))
    }

    let mut info = AgyStepMetaInfo::default();
    let mut offset = 0usize;
    while offset < buf.len() {
        let Some((tag, next)) = read_varint(buf, offset) else { break };
        offset = next;
        let field_num = tag >> 3;
        let wire_type = tag & 7;
        match wire_type {
            0 => {
                let Some((v, next)) = read_varint(buf, offset) else { break };
                offset = next;
                let n = v as i64;
                let ms = if n < MIN_REASONABLE_TS_MS { n * 1000 } else { n };
                if field_num == 1 && info.start_ms == 0 {
                    info.start_ms = ms;
                } else if (field_num == 7 || field_num == 8) && info.end_ms == 0 {
                    info.end_ms = ms;
                }
            }
            2 => {
                let Some((len, next)) = read_varint(buf, offset) else { break };
                offset = next;
                let len = len as usize;
                if offset + len > buf.len() {
                    break;
                }
                let slice = &buf[offset..offset + len];
                offset += len;
                if field_num == 1 && info.start_ms == 0 {
                    info.start_ms = decode_ts_bytes(slice);
                } else if (field_num == 7 || field_num == 8) && info.end_ms == 0 {
                    info.end_ms = decode_ts_bytes(slice);
                } else if field_num == 9 && info.output_tokens == 0 {
                    info.output_tokens = decode_usage_output_tokens(slice);
                }
            }
            1 => offset += 8,
            5 => offset += 4,
            _ => break,
        }
    }
    info
}

#[derive(Debug, Clone)]
struct AgyStreamSample {
    step_idx: i64,
    /// 上一次实际完成增量测速时的字节锚点与时间戳（空轮询或 <250ms 跳过时绝不覆盖）
    anchor_bytes: i64,
    anchor_at_ms: i64,
    /// 最近一次观察到 payload 增长的时间戳（用于 6s 停滞自动过期）
    last_progress_at_ms: i64,
    smoothed_tps: f64,
}

#[derive(Debug, Clone, Copy)]
enum AgySqliteProbe {
    /// step_type=15, status=2 正在流式生成中
    Streaming { tps: Option<f64>, active_ms: i64 },
    /// step_type=15 已完成（status!=2）：返回精确毫秒级完成时间与速率（若在活跃生成窗口内）
    Completed { end_ms: i64, tps: Option<f64> },
}

/// 纯函数推进流式增量采样状态，避免 180ms/250ms 周期冲突吞字节、空轮询虚高尖峰与永不过期
fn advance_agy_stream_sample(
    prev: Option<&AgyStreamSample>,
    step_idx: i64,
    plen: i64,
    start_ms: i64,
    now_ms: i64,
) -> (Option<f64>, AgyStreamSample, i64) {
    if let Some(p) = prev.filter(|p| p.step_idx == step_idx) {
        let delta_bytes = plen - p.anchor_bytes;
        let dt_ms = now_ms - p.anchor_at_ms;
        if delta_bytes > 0 && dt_ms >= AGY_STREAM_MIN_DT_MS {
            let instant = clamp_live_tps(delta_bytes as f64 / AGY_STREAM_BYTES_PER_TOKEN, dt_ms);
            let next_smooth = match instant {
                Some(inst) => {
                    if p.smoothed_tps > 0.0 {
                        ((p.smoothed_tps * 0.35 + inst * 0.65) * 10.0).round() / 10.0
                    } else {
                        inst
                    }
                }
                None => p.smoothed_tps,
            };
            let next = AgyStreamSample {
                step_idx,
                anchor_bytes: plen,
                anchor_at_ms: now_ms,
                last_progress_at_ms: now_ms,
                smoothed_tps: next_smooth,
            };
            let tps = if next_smooth > 0.0 { Some(next_smooth) } else { None };
            return (tps, next, now_ms);
        }

        if delta_bytes > 0 {
            // 间隔 < 250ms：保留旧 anchor_bytes 与 anchor_at_ms 继续累计，绝不吞掉增量字节
            let mut next = p.clone();
            next.last_progress_at_ms = now_ms;
            let tps = if p.smoothed_tps > 0.0 {
                Some(p.smoothed_tps)
            } else if plen > AGY_STREAM_HEADER_OVERHEAD_BYTES && start_ms > 0 && now_ms > start_ms {
                clamp_live_tps(
                    (plen - AGY_STREAM_HEADER_OVERHEAD_BYTES) as f64 / AGY_STREAM_BYTES_PER_TOKEN,
                    now_ms - start_ms,
                )
            } else {
                None
            };
            return (tps, next, now_ms);
        }

        // delta_bytes == 0：流式刷盘间隙，不推进 anchor_at_ms / last_progress_at_ms，超过 6s 真正过期
        let stall_ms = now_ms - p.last_progress_at_ms;
        let tps = if p.smoothed_tps > 0.0 && stall_ms <= AGY_STREAM_STALL_EXPIRY_MS {
            Some(p.smoothed_tps)
        } else {
            None
        };
        return (tps, p.clone(), p.last_progress_at_ms);
    }

    // 首次采样该 step：仅当已累计足够字节时用 start_ms 估算起步速率，否则等待下一个增长窗口
    let initial_tps = if plen > AGY_STREAM_HEADER_OVERHEAD_BYTES + 64 && start_ms > 0 && now_ms > start_ms {
        clamp_live_tps(
            (plen - AGY_STREAM_HEADER_OVERHEAD_BYTES) as f64 / AGY_STREAM_BYTES_PER_TOKEN,
            now_ms - start_ms,
        )
    } else {
        None
    };
    let sample = AgyStreamSample {
        step_idx,
        anchor_bytes: plen,
        anchor_at_ms: now_ms,
        last_progress_at_ms: now_ms,
        smoothed_tps: initial_tps.unwrap_or(0.0),
    };
    (initial_tps, sample, now_ms)
}

#[derive(Debug, Clone)]
struct LiveInput {
    id: String,
    provider: String,
    project: String,
    branch: Option<String>,
    model: Option<String>,
    context_tokens: Option<u64>,
    context_window: Option<u64>,
    started_ms: i64,
    last_activity_ms: i64,
    subagent_activity_ms: Vec<i64>,
    subagent_models: Vec<String>,
    tokens_per_second: Option<f64>,
    /// 该会话最后一条事件是否明确处于已结束态（如 DSH turn/end、Codex task_complete）
    turn_ended: bool,
}

/// Antigravity 单会话 SQLite 元数据缓存（一次只读打开同时提取上下文上限与工作区/分支）
#[derive(Debug, Default, Clone)]
struct AgyDbMeta {
    context_window: Option<u64>,
    project: Option<String>,
    branch: Option<String>,
}

/// 高性能纯原生实时会话与速度采集器（全进程内运行，无 Node 子进程，单次采集 ~2–15ms）
pub struct NativeLiveEngine {
    home: PathBuf,
    agy_samples: HashMap<String, AgyStreamSample>,
    agy_model_cache: HashMap<String, String>,
    agy_model_cache_stamp: Option<(i64, u64)>,
    agy_meta_cache: HashMap<String, (i64, AgyDbMeta)>,
    proc_cache: Option<(i64, HashSet<String>)>,
}

impl NativeLiveEngine {
    pub fn new() -> Self {
        Self {
            home: home_dir(),
            agy_samples: HashMap::new(),
            agy_model_cache: HashMap::new(),
            agy_model_cache_stamp: None,
            agy_meta_cache: HashMap::new(),
            proc_cache: None,
        }
    }

    fn running_processes(&mut self, now_ms: i64) -> Option<HashSet<String>> {
        if let Some((at, ref set)) = self.proc_cache {
            if now_ms - at <= 1_000 {
                return Some(set.clone());
            }
        }
        let fresh = snapshot_running_process_names()?;
        self.proc_cache = Some((now_ms, fresh.clone()));
        Some(fresh)
    }

    pub fn collect(&mut self) -> LiveSessionsBlock {
        let now_ms = now_epoch_ms();
        let window_ms = (LIVE_WINDOW_SECONDS * 1000) as i64;

        let mut inputs = Vec::with_capacity(16);
        self.collect_antigravity(now_ms, window_ms, &mut inputs);
        self.collect_claude(now_ms, window_ms, &mut inputs);
        self.collect_codex(now_ms, window_ms, &mut inputs);
        self.collect_dsh(now_ms, window_ms, &mut inputs);
        self.collect_kimicode(now_ms, window_ms, &mut inputs);
        self.collect_zcode(now_ms, window_ms, &mut inputs);

        // 清理超期流式采样表项，防止内存累积
        self.agy_samples.retain(|_, v| now_ms - v.last_progress_at_ms <= 60_000);

        if let Some(running) = self.running_processes(now_ms) {
            filter_exited_provider_sessions(&mut inputs, &running, now_ms);
        }

        build_live_sessions(inputs, now_ms, LIVE_WINDOW_SECONDS)
    }

    fn lookup_cached_agy_model(&mut self, cascade_id: &str) -> Option<String> {
        let cache_dir = self.home.join(".cache").join("codeburn");
        let path = [13, 12, 11]
            .iter()
            .map(|v| cache_dir.join(format!("antigravity-results.v{v}.json")))
            .find(|p| p.is_file())?;
        let meta = fs::metadata(&path).ok()?;
        let (mtime, _) = file_times_ms(&meta);
        let stamp = (mtime, meta.len());

        if self.agy_model_cache_stamp == Some(stamp) {
            if let Some(hit) = self.agy_model_cache.get(cascade_id) {
                return Some(hit.clone());
            }
        } else {
            self.agy_model_cache.clear();
            self.agy_model_cache_stamp = Some(stamp);
        }

        // 零 DOM 流式切片查找：避免对 30MB+ 缓存反序列化完整 serde_json::Value 树导致内存尖峰
        let raw = fs::read_to_string(&path).ok()?;
        let needle = format!("\"{cascade_id}\"");
        let pos = raw.find(&needle)?;
        let window_end = (pos + 256 * 1024).min(raw.len());
        let slice = &raw[pos..window_end];
        let model_pos = slice.rfind("\"model\":\"")?;
        let after = &slice[model_pos + 9..];
        let end_q = after.find('"')?;
        let found = normalize_display_model(&after[..end_q]);
        if !found.is_empty() {
            self.agy_model_cache.insert(cascade_id.to_string(), found.clone());
            return Some(found);
        }
        None
    }

    fn lookup_agy_db_meta(&mut self, db_path: &Path, key: &str, mtime_ms: i64) -> AgyDbMeta {
        if let Some((cached_mtime, cached_meta)) = self.agy_meta_cache.get(key) {
            if *cached_mtime == mtime_ms {
                return cached_meta.clone();
            }
        }
        let prev = self.agy_meta_cache.get(key).map(|(_, m)| m.clone()).unwrap_or_default();
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
            return prev;
        };
        let _ = conn.busy_timeout(std::time::Duration::from_millis(35));

        let mut meta = AgyDbMeta {
            context_window: prev.context_window,
            project: prev.project,
            branch: prev.branch,
        };

        // 1. 权威上下文上限（独立查询，空表不影响工作区读取）
        if let Ok(mut stmt) = conn.prepare_cached("SELECT data FROM executor_metadata ORDER BY idx DESC LIMIT 1") {
            let blob: Option<Vec<u8>> = stmt
                .query_row([], |r| match r.get_ref(0) {
                    Ok(rusqlite::types::ValueRef::Blob(b)) => Ok(Some(b.to_vec())),
                    Ok(rusqlite::types::ValueRef::Text(t)) => Ok(Some(t.to_vec())),
                    _ => Ok(None),
                })
                .ok()
                .flatten();
            if let Some(win) = blob.as_deref().and_then(parse_agy_executor_context_window) {
                meta.context_window = Some(win);
            }
        }

        // 2. 工作区项目名与 Git 分支（约 700–900B 轻量静态元数据）
        if let Ok(mut stmt) = conn.prepare_cached(
            "SELECT data FROM trajectory_metadata_blob ORDER BY (id = 'main') DESC LIMIT 1",
        ) {
            let blob: Option<Vec<u8>> = stmt
                .query_row([], |r| match r.get_ref(0) {
                    Ok(rusqlite::types::ValueRef::Blob(b)) => Ok(Some(b.to_vec())),
                    Ok(rusqlite::types::ValueRef::Text(t)) => Ok(Some(t.to_vec())),
                    _ => Ok(None),
                })
                .ok()
                .flatten();
            if let Some(raw) = blob.as_deref() {
                let (proj, br) = parse_agy_trajectory_workspace(raw);
                if proj.is_some() {
                    meta.project = proj;
                }
                if br.is_some() {
                    meta.branch = br;
                }
            }
        }

        if self.agy_meta_cache.len() > 256 {
            self.agy_meta_cache.clear();
        }
        self.agy_meta_cache.insert(key.to_string(), (mtime_ms, meta.clone()));
        meta
    }

    fn inspect_agy_sqlite_step(&mut self, db_path: &Path, key: &str, now_ms: i64) -> Option<AgySqliteProbe> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(db_path, flags).ok()?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(35));
        let mut stmt = conn
            .prepare_cached(
                "SELECT idx, status, length(step_payload), metadata FROM steps WHERE step_type = 15 ORDER BY idx DESC LIMIT 1",
            )
            .ok()?;

        let row: Option<(i64, i64, i64, Option<Vec<u8>>)> = stmt
            .query_row([], |r| {
                let idx: i64 = r.get(0)?;
                let status: i64 = r.get(1)?;
                let plen: i64 = r.get::<_, Option<i64>>(2)?.unwrap_or(0);
                let meta_bytes: Option<Vec<u8>> = match r.get_ref(3) {
                    Ok(rusqlite::types::ValueRef::Blob(b)) => Some(b.to_vec()),
                    Ok(rusqlite::types::ValueRef::Text(t)) => Some(t.to_vec()),
                    _ => None,
                };
                Ok((idx, status, plen, meta_bytes))
            })
            .ok();

        let Some((idx, status, plen, meta_bytes)) = row else {
            self.agy_samples.remove(key);
            return None;
        };
        let meta = meta_bytes.as_deref().map(parse_agy_step_metadata).unwrap_or_default();

        if status == 2 {
            let prev = self.agy_samples.get(key);
            let (tps, next_sample, active_ms) =
                advance_agy_stream_sample(prev, idx, plen, meta.start_ms, now_ms);
            self.agy_samples.insert(key.to_string(), next_sample);
            return Some(AgySqliteProbe::Streaming { tps, active_ms });
        }

        // step_type=15 已结束：清理流式采样，并从 metadata 提取精确毫秒起止时间与输出 token
        self.agy_samples.remove(key);
        let gen_win_ms = (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64;
        let tps = if meta.output_tokens > 0
            && meta.start_ms > 0
            && meta.end_ms > meta.start_ms
            && now_ms - meta.end_ms <= gen_win_ms
        {
            clamp_live_tps(meta.output_tokens as f64, meta.end_ms - meta.start_ms)
        } else {
            None
        };
        Some(AgySqliteProbe::Completed {
            end_ms: meta.end_ms,
            tps,
        })
    }

    fn collect_antigravity(&mut self, now_ms: i64, window_ms: i64, out: &mut Vec<LiveInput>) {
        const VARIANTS: &[(&str, &str)] = &[
            ("antigravity", "antigravity"),
            ("antigravity-cli", "antigravity-cli"),
            ("antigravity-ide", "antigravity-ide"),
        ];

        struct AgyCand {
            id: String,
            dir_name: &'static str,
            project_label: &'static str,
            mtime_ms: i64,
            birth_ms: i64,
        }

        let mut sessions: HashMap<String, AgyCand> = HashMap::new();
        for &(dir_name, project_label) in VARIANTS {
            let conv_dir = self.home.join(".gemini").join(dir_name).join("conversations");
            let Ok(rd) = fs::read_dir(&conv_dir) else { continue };
            for entry in rd.flatten() {
                let fname = entry.file_name();
                let name = fname.to_string_lossy();
                // 严格排除 .db-shm：SQLite 任何只读打开都会刷新 -shm 的 mtime，导致自激死循环
                let (cascade_id, is_wal) = if let Some(s) = name.strip_suffix(".db-wal") {
                    (s, true)
                } else if let Some(s) = name.strip_suffix(".db") {
                    (s, false)
                } else if let Some(s) = name.strip_suffix(".pb") {
                    (s, false)
                } else {
                    continue;
                };
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                // 0 字节 .db-wal 是 checkpoint 截断后的空文件，不代表当前有写入
                if is_wal && meta.len() == 0 {
                    continue;
                }
                let (mtime_ms, birth_ms) = file_times_ms(&meta);
                if now_ms - mtime_ms > window_ms {
                    continue;
                }
                let key = format!("{dir_name}:{cascade_id}");
                sessions
                    .entry(key)
                    .and_modify(|e| {
                        if mtime_ms > e.mtime_ms {
                            e.mtime_ms = mtime_ms;
                        }
                        if birth_ms < e.birth_ms {
                            e.birth_ms = birth_ms;
                        }
                    })
                    .or_insert(AgyCand {
                        id: cascade_id.to_string(),
                        dir_name,
                        project_label,
                        mtime_ms,
                        birth_ms,
                    });
            }
        }

        let gen_win_ms = (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64;
        for (key, cand) in sessions {
            let transcript_path = self
                .home
                .join(".gemini")
                .join(cand.dir_name)
                .join("brain")
                .join(&cand.id)
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            let Ok(t_meta) = fs::metadata(&transcript_path) else { continue };
            if !t_meta.is_file() {
                continue;
            }
            let (t_mtime_ms, _) = file_times_ms(&t_meta);
            if now_ms - t_mtime_ms > window_ms {
                continue;
            }

            let mut model: Option<String> = None;
            let mut context_tokens: Option<u64> = None;
            let mut transcript_tps: Option<f64> = None;
            let mut last_activity_ms = cand.mtime_ms.max(t_mtime_ms);

            if let Some(tail) = read_tail(&transcript_path, TAIL_BYTES) {
                let mut next_step_ms: Option<i64> = None;
                for line in tail.lines().rev() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(rec) = serde_json::from_str::<Value>(trimmed) else { continue };
                    let rec_type = rec.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    let created_ms = rec.get("created_at").and_then(|v| v.as_str()).and_then(parse_iso_ms);
                    if model.is_none() {
                        if let Some(m) = rec.get("model").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                            model = Some(normalize_display_model(m));
                        }
                    }
                    if context_tokens.is_none() {
                        if let Some(inp) = rec.get("input_tokens").and_then(|v| v.as_u64()) {
                            let cache = rec.get("cache_read_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                            let cache_w = rec.get("cache_write_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                            let out_t = rec.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                            if inp + cache + cache_w + out_t > 0 {
                                context_tokens = Some(inp + cache + cache_w + out_t);
                            }
                        }
                    }
                    if transcript_tps.is_none() && rec_type == "PLANNER_RESPONSE" {
                        if let (Some(out_tok), Some(c_ms)) = (
                            rec.get("output_tokens").and_then(|v| v.as_u64()),
                            created_ms,
                        ) {
                            if out_tok > 0 {
                                let end_ms = match next_step_ms {
                                    Some(n) if n > c_ms => n,
                                    _ if t_mtime_ms > c_ms => t_mtime_ms,
                                    _ => 0,
                                };
                                if end_ms > c_ms && now_ms - end_ms <= gen_win_ms {
                                    transcript_tps = clamp_live_tps(out_tok as f64, end_ms - c_ms);
                                }
                            }
                        }
                    }
                    // USER_INPUT 是用户空闲良久后才发出的下一轮输入，不能作为上一条 PLANNER_RESPONSE 的结束时间
                    if rec_type != "USER_INPUT" {
                        if let Some(c_ms) = created_ms {
                            next_step_ms = Some(c_ms);
                        }
                    } else {
                        next_step_ms = None;
                    }
                    if model.is_some() && context_tokens.is_some() && transcript_tps.is_some() {
                        break;
                    }
                }
            }

            let db_path = self
                .home
                .join(".gemini")
                .join(cand.dir_name)
                .join("conversations")
                .join(format!("{}.db", cand.id));

            let mut tokens_per_second = transcript_tps;
            if now_ms - last_activity_ms <= gen_win_ms {
                if let Some(probe) = self.inspect_agy_sqlite_step(&db_path, &key, now_ms) {
                    match probe {
                        AgySqliteProbe::Streaming { tps, active_ms } => {
                            tokens_per_second = tps;
                            if active_ms > last_activity_ms {
                                last_activity_ms = active_ms;
                            }
                        }
                        AgySqliteProbe::Completed { end_ms, tps } => {
                            // SQLite 权威确认模型已非流式：仅当精确完成时间仍在 15s 内才上报精确速率，避免工具执行期复用陈旧速率
                            if end_ms > 0 {
                                tokens_per_second = tps;
                            }
                        }
                    }
                }
            }

            if model.is_none() {
                model = self.lookup_cached_agy_model(&cand.id);
            }

            // 一次只读查询同步提取 Antigravity 权威上下文上限与工作区/Git 分支，并按 mtime 缓存
            let db_meta = if db_path.is_file() {
                self.lookup_agy_db_meta(&db_path, &key, cand.mtime_ms)
            } else {
                AgyDbMeta::default()
            };
            let context_window = db_meta.context_window.or_else(|| match (&model, context_tokens) {
                (Some(m), Some(ctx)) => reported_context_window(m, ctx),
                _ => None,
            });
            let project = db_meta
                .project
                .unwrap_or_else(|| cand.project_label.to_string());

            out.push(LiveInput {
                id: cand.id,
                provider: "antigravity".to_string(),
                project,
                branch: db_meta.branch,
                model,
                context_tokens,
                context_window,
                started_ms: cand.birth_ms,
                last_activity_ms,
                subagent_activity_ms: Vec::new(),
                subagent_models: Vec::new(),
                tokens_per_second,
                turn_ended: false,
            });
        }
    }

    fn collect_claude(&self, now_ms: i64, window_ms: i64, out: &mut Vec<LiveInput>) {
        let mut roots = vec![self.home.join(".claude").join("projects")];
        if let Some(appdata) = std::env::var_os("APPDATA") {
            roots.push(PathBuf::from(appdata).join("Claude").join("local-agent-mode-sessions"));
        }

        let mut live_files: Vec<(PathBuf, i64, i64)> = Vec::new();
        for root in roots {
            if !root.is_dir() {
                continue;
            }
            walk_recent_jsonl(&root, now_ms, window_ms, 4, &mut live_files);
        }
        if live_files.is_empty() {
            return;
        }

        let mut parents: HashMap<String, LiveInput> = HashMap::new();
        struct SidechainRec {
            session_id: String,
            mtime_ms: i64,
            path: PathBuf,
            model: Option<String>,
            tps: Option<f64>,
        }
        let mut sidechains: Vec<SidechainRec> = Vec::new();

        for (path, mtime_ms, birth_ms) in live_files {
            let scan = scan_claude_transcript(&path);
            let norm = path.to_string_lossy().replace('\\', "/").to_lowercase();
            if scan.is_sidechain || norm.contains("/subagents/") {
                sidechains.push(SidechainRec {
                    session_id: scan.session_id,
                    mtime_ms,
                    path,
                    model: scan.model,
                    tps: scan.tokens_per_second,
                });
                continue;
            }
            let fallback_proj = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "claude".to_string());
            let project = if scan.cwd.is_empty() {
                fallback_proj
            } else {
                path_basename(&scan.cwd)
            };
            parents.insert(
                scan.session_id.clone(),
                LiveInput {
                    id: scan.session_id,
                    provider: "claude".to_string(),
                    project,
                    branch: scan.branch,
                    model: scan.model,
                    context_tokens: scan.context_tokens,
                    context_window: scan.context_window,
                    started_ms: birth_ms,
                    last_activity_ms: mtime_ms,
                    subagent_activity_ms: Vec::new(),
                    subagent_models: Vec::new(),
                    tokens_per_second: scan.tokens_per_second,
                    turn_ended: false,
                },
            );
        }

        let mut sub_tps_sum: HashMap<String, f64> = HashMap::new();
        for sc in sidechains {
            if !parents.contains_key(&sc.session_id) {
                let norm = sc.path.to_string_lossy().replace('\\', "/");
                if let Some(idx) = norm.rfind("/subagents/") {
                    let parent_path = PathBuf::from(format!("{}.jsonl", &sc.path.to_string_lossy()[..idx]));
                    if let Ok(meta) = fs::metadata(&parent_path) {
                        if meta.is_file() {
                            let (pm, pb) = file_times_ms(&meta);
                            let scan = scan_claude_transcript(&parent_path);
                            let project = if scan.cwd.is_empty() {
                                sc.session_id.clone()
                            } else {
                                path_basename(&scan.cwd)
                            };
                            parents.insert(
                                scan.session_id.clone(),
                                LiveInput {
                                    id: scan.session_id,
                                    provider: "claude".to_string(),
                                    project,
                                    branch: scan.branch,
                                    model: scan.model,
                                    context_tokens: scan.context_tokens,
                                    context_window: scan.context_window,
                                    started_ms: pb,
                                    last_activity_ms: pm,
                                    subagent_activity_ms: Vec::new(),
                                    subagent_models: Vec::new(),
                                    tokens_per_second: scan.tokens_per_second,
                                    turn_ended: false,
                                },
                            );
                        }
                    }
                }
            }
            if let Some(parent) = parents.get_mut(&sc.session_id) {
                parent.subagent_activity_ms.push(sc.mtime_ms);
                if let Some(m) = sc.model {
                    parent.subagent_models.push(m);
                }
                if let Some(sc_tps) = sc.tps {
                    if now_ms - sc.mtime_ms <= (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64 {
                        *sub_tps_sum.entry(sc.session_id.clone()).or_insert(0.0) += sc_tps;
                    }
                }
            }
        }

        // 统一汇总父会话与所有活跃子智能体速率（修复父会话空闲时多子智能体互相覆盖的 Bug）
        for (sid, sub_sum) in sub_tps_sum {
            if let Some(parent) = parents.get_mut(&sid) {
                let parent_active =
                    now_ms - parent.last_activity_ms <= (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64;
                let base = if parent_active {
                    parent.tokens_per_second.unwrap_or(0.0)
                } else {
                    0.0
                };
                parent.tokens_per_second = Some(((base + sub_sum) * 10.0).round() / 10.0);
            }
        }

        out.extend(parents.into_values());
    }

    fn collect_codex(&self, now_ms: i64, window_ms: i64, out: &mut Vec<LiveInput>) {
        let codex_home = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home.join(".codex"));
        let sessions_root = codex_home.join("sessions");
        if !sessions_root.is_dir() {
            return;
        }
        let today = Local::now();
        // 扫描近 7 天目录（仅读取未压缩 .jsonl），兼容跨多天持续使用的 Codex 长会话
        for offset in 0i64..=6i64 {
            let d = today - Duration::days(offset);
            let dir = sessions_root
                .join(d.format("%Y").to_string())
                .join(d.format("%m").to_string())
                .join(d.format("%d").to_string());
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("rollout-") || !name.ends_with(".jsonl") {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                let (mtime_ms, birth_ms) = file_times_ms(&meta);
                let path = entry.path();
                let Some(tail) = read_tail(&path, TAIL_BYTES) else { continue };

                let parsed = parse_codex_tail(&tail);
                let last_activity_ms = mtime_ms.max(parsed.tail_ts_ms);
                if now_ms - last_activity_ms > window_ms {
                    continue;
                }

                let gen_win_ms = (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64;
                let tps = match (parsed.tps, parsed.latest_end_ms) {
                    (Some(v), end_ms) if end_ms > 0 && now_ms - end_ms <= gen_win_ms => Some(v),
                    _ => None,
                };

                let mut project = "codex".to_string();
                let mut id = name.trim_end_matches(".jsonl").to_string();
                if let Some(head) = read_head(&path, 64 * 1024) {
                    if let Some(first) = head.lines().next() {
                        if let Ok(v) = serde_json::from_str::<Value>(first) {
                            if let Some(sid) = v.pointer("/payload/id").and_then(|x| x.as_str()) {
                                id = sid.to_string();
                            }
                            if let Some(cwd) = v.pointer("/payload/cwd").and_then(|x| x.as_str()) {
                                project = path_basename(cwd);
                            }
                        } else {
                            // 若首行 session_meta 超长被截断，回退提取前部 id 与 cwd 字段
                            if let Some(sid) = extract_json_string_field(first, "id") {
                                id = sid;
                            }
                            if let Some(cwd) = extract_json_string_field(first, "cwd") {
                                project = path_basename(&cwd);
                            }
                        }
                    }
                }

                let context_window = parsed.context_window.or_else(|| {
                    match (&parsed.model, parsed.context_tokens) {
                        (Some(m), Some(ctx)) => reported_context_window(m, ctx),
                        _ => None,
                    }
                });

                out.push(LiveInput {
                    id,
                    provider: "codex".to_string(),
                    project,
                    branch: None,
                    model: parsed.model,
                    context_tokens: parsed.context_tokens,
                    context_window,
                    started_ms: birth_ms,
                    last_activity_ms,
                    subagent_activity_ms: Vec::new(),
                    subagent_models: Vec::new(),
                    tokens_per_second: tps,
                    turn_ended: parsed.turn_ended,
                });
            }
        }
    }

    fn collect_dsh(&self, now_ms: i64, window_ms: i64, out: &mut Vec<LiveInput>) {
        let dsh_home = std::env::var_os("DSH_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home.join(".dsh"));
        let sessions_dir = dsh_home.join("sessions");
        let Ok(proj_rd) = fs::read_dir(&sessions_dir) else { return };

        for proj_entry in proj_rd.flatten() {
            let proj_path = proj_entry.path();
            if !proj_path.is_dir() {
                continue;
            }
            let dir_name = proj_entry.file_name().to_string_lossy().into_owned();
            let Ok(sess_rd) = fs::read_dir(&proj_path) else { continue };
            for sess_entry in sess_rd.flatten() {
                let sname = sess_entry.file_name().to_string_lossy().into_owned();
                if !sname.starts_with("session-") || !sess_entry.path().is_dir() {
                    continue;
                }
                let Ok(file_rd) = fs::read_dir(sess_entry.path()) else { continue };
                let mut best: Option<(PathBuf, u32, bool, i64, i64)> = None;
                for f in file_rd.flatten() {
                    let fname = f.file_name().to_string_lossy().into_owned();
                    let Some((ver, compressed)) = parse_dsh_session_filename(&fname) else {
                        continue;
                    };
                    let Ok(meta) = f.metadata() else { continue };
                    if !meta.is_file() {
                        continue;
                    }
                    let (mtime_ms, birth_ms) = file_times_ms(&meta);
                    if now_ms - mtime_ms > window_ms {
                        continue;
                    }
                    let better = match &best {
                        None => true,
                        Some((_, bv, bc, _, _)) => ver > *bv || (ver == *bv && compressed && !*bc),
                    };
                    if better {
                        best = Some((f.path(), ver, compressed, mtime_ms, birth_ms));
                    }
                }
                let Some((file_path, _, compressed, mtime_ms, birth_ms)) = best else { continue };
                let Some((header_line, tail_lines)) = read_dsh_header_and_tail(&file_path, compressed) else {
                    continue;
                };

                let Some(mut input) = parse_dsh_live_lines(
                    header_line.as_deref(),
                    &tail_lines,
                    &dir_name,
                    sname.trim_start_matches("session-"),
                    mtime_ms,
                    birth_ms,
                    now_ms,
                    window_ms,
                ) else {
                    continue;
                };
                if input.context_window.is_none() {
                    input.context_window = match (&input.model, input.context_tokens) {
                        (Some(m), Some(ctx)) => reported_context_window(m, ctx),
                        _ => None,
                    };
                }
                out.push(input);
            }
        }
    }

    fn collect_kimicode(&self, now_ms: i64, window_ms: i64, out: &mut Vec<LiveInput>) {
        let sessions_root = self.home.join(".kimi").join("sessions");
        let Ok(work_rd) = fs::read_dir(&sessions_root) else { return };
        for work_entry in work_rd.flatten() {
            if !work_entry.path().is_dir() {
                continue;
            }
            let work_name = work_entry.file_name().to_string_lossy().into_owned();
            let Ok(sess_rd) = fs::read_dir(work_entry.path()) else { continue };
            for sess_entry in sess_rd.flatten() {
                let sdir = sess_entry.path();
                if !sdir.is_dir() {
                    continue;
                }
                let agents_dir = sdir.join("agents");
                let Ok(ag_rd) = fs::read_dir(&agents_dir) else { continue };
                let mut main_ms = 0i64;
                let mut sub_ms = Vec::new();
                for ag in ag_rd.flatten() {
                    let wire = ag.path().join("wire.jsonl");
                    let Ok(meta) = fs::metadata(&wire) else { continue };
                    let (m, _) = file_times_ms(&meta);
                    if ag.file_name() == "main" {
                        main_ms = m;
                    } else if now_ms - m <= window_ms {
                        sub_ms.push(m);
                    }
                }
                if (main_ms == 0 || now_ms - main_ms > window_ms) && sub_ms.is_empty() {
                    continue;
                }
                let mut model: Option<String> = None;
                let mut ctx_tok: Option<u64> = None;
                let mut ctx_win: Option<u64> = None;
                let mut latest_out: u64 = 0;
                let mut latest_out_ms: i64 = 0;
                let mut req_start_ms: i64 = 0;
                if let Some(tail) = read_tail(&agents_dir.join("main").join("wire.jsonl"), TAIL_BYTES) {
                    for line in tail.lines().rev() {
                        let Ok(rec) = serde_json::from_str::<Value>(line) else { continue };
                        let ev_time = rec.get("time").and_then(|v| v.as_i64()).map(|t| {
                            if t < MIN_REASONABLE_TS_MS { t * 1000 } else { t }
                        });
                        match rec.get("type").and_then(|v| v.as_str()) {
                            Some("llm.request") => {
                                if model.is_none() {
                                    model = rec.get("model").and_then(|v| v.as_str()).map(normalize_display_model);
                                    ctx_win = rec.get("maxTokens").and_then(|v| v.as_u64());
                                }
                                if latest_out > 0 && req_start_ms == 0 {
                                    if let Some(t) = ev_time {
                                        if t < latest_out_ms {
                                            req_start_ms = t;
                                        }
                                    }
                                }
                            }
                            Some("usage.record") if latest_out == 0 => {
                                let out_t = rec
                                    .pointer("/usage/output")
                                    .or_else(|| rec.pointer("/usage/output_tokens"))
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0);
                                if out_t > 0 {
                                    if let Some(t) = ev_time {
                                        latest_out = out_t;
                                        latest_out_ms = t;
                                    }
                                }
                            }
                            Some("token_counting.measured") if ctx_tok.is_none() => {
                                ctx_tok = rec.get("tokens").and_then(|v| v.as_u64());
                            }
                            _ => {}
                        }
                        if model.is_some() && ctx_tok.is_some() && req_start_ms > 0 {
                            break;
                        }
                    }
                }
                if ctx_tok.is_none() || ctx_win.is_none() {
                    ctx_tok = None;
                    ctx_win = None;
                }
                let gen_win_ms = (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64;
                let tps = if latest_out > 0
                    && req_start_ms > 0
                    && latest_out_ms > req_start_ms
                    && now_ms - latest_out_ms <= gen_win_ms
                {
                    clamp_live_tps(latest_out as f64, latest_out_ms - req_start_ms)
                } else {
                    None
                };
                let sid = sess_entry
                    .file_name()
                    .to_string_lossy()
                    .trim_start_matches("session_")
                    .to_string();
                out.push(LiveInput {
                    id: sid,
                    provider: "kimicode".to_string(),
                    project: work_name.clone(),
                    branch: None,
                    model,
                    context_tokens: ctx_tok,
                    context_window: ctx_win,
                    started_ms: main_ms,
                    last_activity_ms: main_ms,
                    subagent_activity_ms: sub_ms,
                    subagent_models: Vec::new(),
                    tokens_per_second: tps,
                    turn_ended: false,
                });
            }
        }
    }

    fn collect_zcode(&self, now_ms: i64, window_ms: i64, out: &mut Vec<LiveInput>) {
        let db_path = self.home.join(".zcode").join("cli").join("db").join("db.sqlite");
        let Ok(db_meta) = fs::metadata(&db_path) else { return };
        if !db_meta.is_file() {
            return;
        }
        let (db_m, _) = file_times_ms(&db_meta);
        let wal_m = fs::metadata(format!("{}-wal", db_path.display()))
            .ok()
            .filter(|m| m.len() > 0)
            .map(|m| file_times_ms(&m).0)
            .unwrap_or(0);
        let cutoff = now_ms - window_ms;
        if db_m.max(wal_m) < cutoff {
            return;
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let Ok(conn) = Connection::open_with_flags(&db_path, flags) else { return };
        let _ = conn.busy_timeout(std::time::Duration::from_millis(35));
        let Ok(mut stmt) = conn.prepare(
            "SELECT s.id, s.directory, s.time_created, s.time_updated FROM session s \
             WHERE s.time_updated >= ?1 OR EXISTS(SELECT 1 FROM model_usage m WHERE m.session_id = s.id AND COALESCE(m.completed_at, m.started_at) >= ?1)",
        ) else {
            return;
        };
        let rows = stmt
            .query_map([cutoff], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                ))
            })
            .ok();
        let Some(rows) = rows else { return };
        let gen_win_ms = (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64;
        for row in rows.flatten() {
            let (id, directory, time_created, time_updated) = row;
            let mut usage_stmt = match conn.prepare(
                "SELECT model_id, input_tokens, output_tokens, reasoning_tokens, cache_read_input_tokens, cache_creation_input_tokens, started_at, completed_at \
                 FROM model_usage WHERE session_id = ?1 ORDER BY started_at DESC, id DESC LIMIT 5",
            ) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let usage_rows: Vec<(String, u64, u64, u64, u64, u64, i64, Option<i64>)> = usage_stmt
                .query_map([&id], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                        r.get::<_, Option<i64>>(1)?.unwrap_or(0).max(0) as u64,
                        r.get::<_, Option<i64>>(2)?.unwrap_or(0).max(0) as u64,
                        r.get::<_, Option<i64>>(3)?.unwrap_or(0).max(0) as u64,
                        r.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as u64,
                        r.get::<_, Option<i64>>(5)?.unwrap_or(0).max(0) as u64,
                        r.get::<_, Option<i64>>(6)?.unwrap_or(0),
                        r.get::<_, Option<i64>>(7)?,
                    ))
                })
                .ok()
                .map(|it| it.flatten().collect())
                .unwrap_or_default();

            let latest_any = usage_rows.first();
            let latest_nz = usage_rows
                .iter()
                .find(|r| r.1 > 0 || r.2 > 0 || r.3 > 0 || r.4 > 0)
                .or(latest_any);
            let usage_ms = latest_any.map(|r| r.7.unwrap_or(r.6)).unwrap_or(0);
            let last_activity_ms = time_updated.max(usage_ms);
            if now_ms - last_activity_ms > window_ms {
                continue;
            }
            let (model, context_tokens) = if let Some(r) = latest_nz {
                let m = if r.0.is_empty() { None } else { Some(normalize_display_model(&r.0)) };
                // ZCode 按 OpenAI 风格把 cache_read 与 cache_creation 折叠在 input_tokens 内，不可重复叠加 cache_creation
                let prompt_tok = r.1.max(r.4.saturating_add(r.5));
                let tot = prompt_tok.saturating_add(r.2).saturating_add(r.3);
                (m, if tot > 0 { Some(tot) } else { None })
            } else {
                (None, None)
            };
            let context_window = match (&model, context_tokens) {
                (Some(m), Some(ctx)) => reported_context_window(m, ctx),
                _ => None,
            };
            // 仅使用最新一条 model_usage 算实时速率，包含 reasoning_tokens，绝不借用更早已完成行的旧速率
            let tps = if let Some(r) = latest_any {
                let gen_tok = r.2.saturating_add(r.3);
                let end_at = r.7.unwrap_or(now_ms);
                if gen_tok > 0 && r.6 > 0 && end_at > r.6 && now_ms - end_at <= gen_win_ms {
                    clamp_live_tps(gen_tok as f64, end_at - r.6)
                } else {
                    None
                }
            } else {
                None
            };
            let turn_ended = latest_any.is_some_and(|r| r.7.is_some());
            let project = if directory.is_empty() {
                "zcode".to_string()
            } else {
                path_basename(&directory)
            };
            out.push(LiveInput {
                id,
                provider: "zcode".to_string(),
                project,
                branch: None,
                model,
                context_tokens,
                context_window,
                started_ms: if time_created > 0 { time_created } else { last_activity_ms },
                last_activity_ms,
                subagent_activity_ms: Vec::new(),
                subagent_models: Vec::new(),
                tokens_per_second: tps,
                turn_ended,
            });
        }
    }
}

/// 过滤对应客户端/CLI 进程已彻底退出的幽灵会话
fn filter_exited_provider_sessions(
    inputs: &mut Vec<LiveInput>,
    running_exes: &HashSet<String>,
    now_ms: i64,
) {
    inputs.retain(|inp| {
        if is_harness_process_running(running_exes, &inp.provider) {
            return true;
        }
        // 进程未运行：若该轮已明确结束（turn/end、task_complete 等），立刻移除；
        // 否则仅在最近 5s 内仍在持续写入时保留（兼容 WSL / 外部包装流式写入）
        if inp.turn_ended {
            return false;
        }
        let mut last_ms = inp.last_activity_ms;
        for &sm in &inp.subagent_activity_ms {
            if sm > last_ms {
                last_ms = sm;
            }
        }
        last_ms > 0 && now_ms - last_ms <= EXITED_PROCESS_GRACE_MS
    });
}

fn extract_json_string_field(raw: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let pos = raw.find(&needle)?;
    let rest = &raw[pos + needle.len()..];
    let mut out = String::new();
    let mut esc = false;
    for ch in rest.chars() {
        if esc {
            out.push(ch);
            esc = false;
            continue;
        }
        if ch == '\\' {
            esc = true;
            continue;
        }
        if ch == '"' {
            return if out.is_empty() { None } else { Some(out) };
        }
        out.push(ch);
    }
    None
}

#[derive(Debug, Default)]
struct CodexTailInfo {
    model: Option<String>,
    context_tokens: Option<u64>,
    context_window: Option<u64>,
    tail_ts_ms: i64,
    latest_end_ms: i64,
    tps: Option<f64>,
    turn_ended: bool,
}

/// 倒序解析 Codex rollout 尾部：优先使用精确落盘的 token_usage_record，并准确回溯到真实步骤起点边界
fn parse_codex_tail(tail: &str) -> CodexTailInfo {
    let mut info = CodexTailInfo::default();
    let mut latest_out: u64 = 0;
    let mut latest_end_ms: i64 = 0;
    let mut latest_start_ms: i64 = 0;
    let mut fallback_tc_out: u64 = 0;
    let mut fallback_tc_end_ms: i64 = 0;
    let mut fallback_tc_start_ms: i64 = 0;
    let mut saw_first_event = false;

    for line in tail.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<Value>(trimmed) else { continue };
        let parsed_ts = rec.get("timestamp").and_then(|v| v.as_str()).and_then(parse_iso_ms);
        let rec_type = rec.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let ptype = rec.pointer("/payload/type").and_then(|v| v.as_str()).unwrap_or("");

        if !saw_first_event {
            saw_first_event = true;
            if rec_type == "event_msg" && ptype == "task_complete" {
                info.turn_ended = true;
            }
        }
        if info.tail_ts_ms == 0 {
            if let Some(ts) = parsed_ts {
                info.tail_ts_ms = ts;
            }
        }
        if info.model.is_none() {
            if let Some(m) = rec
                .pointer("/payload/model")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                info.model = Some(normalize_display_model(m));
            }
        }
        if info.context_tokens.is_none() {
            if let Some(tot) = rec
                .pointer("/payload/info/last_token_usage/total_tokens")
                .or_else(|| rec.pointer("/payload/usage/total_tokens"))
                .and_then(|v| v.as_u64())
            {
                info.context_tokens = Some(tot);
            }
        }
        if info.context_window.is_none() {
            if let Some(cw) = rec
                .pointer("/payload/info/model_context_window")
                .and_then(|v| v.as_u64())
                .filter(|&w| w > 0)
            {
                info.context_window = Some(cw);
            }
        }

        let is_boundary = |ts: i64, end_ms: i64| -> bool {
            if ts >= end_ms.saturating_sub(50) {
                return false;
            }
            if rec_type == "turn_context" || rec_type == "token_usage_record" {
                return true;
            }
            if rec_type == "response_item" {
                if matches!(ptype, "custom_tool_call_output" | "function_call_output") {
                    return true;
                }
                if ptype == "message"
                    && rec.pointer("/payload/role").and_then(|v| v.as_str()) == Some("user")
                {
                    return true;
                }
            }
            if rec_type == "event_msg" {
                if matches!(
                    ptype,
                    "task_started"
                        | "user_message"
                        | "exec_command_end"
                        | "mcp_tool_call_end"
                        | "patch_apply_end"
                ) {
                    return true;
                }
                if ptype == "token_count" && rec.pointer("/payload/info").is_some_and(|v| !v.is_null()) {
                    return true;
                }
            }
            false
        };

        if latest_out == 0 && rec_type == "token_usage_record" {
            if let (Some(o), Some(ts)) = (
                rec.pointer("/payload/usage/output_tokens").and_then(|v| v.as_u64()),
                parsed_ts,
            ) {
                if o > 0 {
                    latest_out = o;
                    latest_end_ms = ts;
                }
            }
        } else if latest_out > 0 && latest_start_ms == 0 {
            if let Some(ts) = parsed_ts {
                if is_boundary(ts, latest_end_ms) {
                    latest_start_ms = ts;
                }
            }
        }

        if latest_out == 0 && fallback_tc_out == 0 && rec_type == "event_msg" && ptype == "token_count" {
            if let (Some(o), Some(ts)) = (
                rec.pointer("/payload/info/last_token_usage/output_tokens").and_then(|v| v.as_u64()),
                parsed_ts,
            ) {
                if o > 0 {
                    fallback_tc_out = o;
                    fallback_tc_end_ms = ts;
                }
            }
        } else if latest_out == 0 && fallback_tc_out > 0 && fallback_tc_start_ms == 0 {
            if let Some(ts) = parsed_ts {
                if is_boundary(ts, fallback_tc_end_ms) {
                    fallback_tc_start_ms = ts;
                }
            }
        }

        if info.tail_ts_ms > 0
            && info.model.is_some()
            && info.context_tokens.is_some()
            && info.context_window.is_some()
            && (latest_start_ms > 0 || (latest_out == 0 && fallback_tc_start_ms > 0))
        {
            break;
        }
    }

    let (out_tok, end_ms, start_ms) = if latest_out > 0 {
        (latest_out, latest_end_ms, latest_start_ms)
    } else {
        (fallback_tc_out, fallback_tc_end_ms, fallback_tc_start_ms)
    };
    info.latest_end_ms = end_ms;
    if out_tok > 0 && start_ms > 0 && end_ms > start_ms {
        info.tps = clamp_live_tps(out_tok as f64, end_ms - start_ms);
    }
    info
}

/// 严格对齐 src/providers/dsh.ts 的 `SESSION_LOG_NAME` 版本号解析（无版本号为 v0）
fn parse_dsh_session_filename(fname: &str) -> Option<(u32, bool)> {
    let (base, compressed) = if let Some(b) = fname.strip_suffix(".zstd") {
        (b, true)
    } else {
        (fname, false)
    };
    let rest = base.strip_prefix("session")?.strip_suffix(".jsonl")?;
    if rest.is_empty() {
        return Some((0, compressed));
    }
    let ver_str = rest.strip_prefix(".v")?;
    let ver = ver_str.parse::<u32>().ok()?;
    Some((ver, compressed))
}

/// 扫描独立拼接的 zstd 帧边界，安全忽略尾部写入撕裂的不完整帧（与 dsh.ts scanZstdFrames 严格一致）
fn scan_zstd_frames(buf: &[u8]) -> Vec<(usize, usize)> {
    const ZSTD_MAGIC: u32 = 0xFD2F_B528;
    let mut frames = Vec::new();
    let mut off = 0usize;
    while off + 4 <= buf.len() {
        let start = off;
        let magic = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
        if magic != ZSTD_MAGIC {
            break;
        }
        off += 4;
        if off >= buf.len() {
            break;
        }
        let desc = buf[off];
        off += 1;
        if (desc & 24) != 0 {
            break;
        }
        let csf = (desc >> 6) as usize;
        let single_seg = (desc & 32) != 0;
        let checksum = (desc & 4) != 0;
        let dict_flag = (desc & 3) as usize;
        let dict_bytes = if dict_flag == 3 { 4 } else { dict_flag };
        let content_size_bytes = if csf == 0 {
            if single_seg { 1 } else { 0 }
        } else {
            1usize << csf
        };
        let rem_hdr = (if single_seg { 0 } else { 1 }) + dict_bytes + content_size_bytes;
        if off + rem_hdr > buf.len() {
            break;
        }
        off += rem_hdr;
        let mut complete = false;
        while off + 3 <= buf.len() {
            let bh = (buf[off] as usize)
                | ((buf[off + 1] as usize) << 8)
                | ((buf[off + 2] as usize) << 16);
            off += 3;
            let last_block = (bh & 1) != 0;
            let block_type = (bh >> 1) & 3;
            let block_size = bh >> 3;
            if block_type == 3 {
                complete = false;
                break;
            }
            let payload_bytes = if block_type == 1 { 1 } else { block_size };
            if off + payload_bytes > buf.len() {
                complete = false;
                break;
            }
            off += payload_bytes;
            if last_block {
                complete = true;
                break;
            }
        }
        if !complete {
            break;
        }
        if checksum {
            if off + 4 > buf.len() {
                break;
            }
            off += 4;
        }
        frames.push((start, off));
    }
    frames
}

/// 仅解压第 0 帧（session header）与末尾 4 帧，避免每 180ms 全量解压数百帧且免疫写入撕裂
fn read_dsh_header_and_tail(path: &Path, compressed: bool) -> Option<(Option<String>, Vec<String>)> {
    if !compressed {
        let header = read_head(path, 8192)
            .and_then(|h| h.lines().find(|l| !l.trim().is_empty()).map(|s| s.to_string()));
        let tail = read_tail(path, TAIL_BYTES)?;
        let lines = tail
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|s| s.to_string())
            .collect();
        return Some((header, lines));
    }

    let bytes = fs::read(path).ok()?;
    let frames = scan_zstd_frames(&bytes);
    if frames.is_empty() {
        return None;
    }
    let decode_frame = |(a, b): (usize, usize)| -> Option<String> {
        zstd::decode_all(&bytes[a..b])
            .ok()
            .map(|out| String::from_utf8_lossy(&out).into_owned())
    };
    let header_line = decode_frame(frames[0])
        .and_then(|t| t.lines().find(|l| !l.trim().is_empty()).map(|s| s.to_string()));
    let tail_start = frames.len().saturating_sub(4);
    let mut tail_lines = Vec::new();
    for &fr in &frames[tail_start..] {
        if let Some(t) = decode_frame(fr) {
            for line in t.lines() {
                if !line.trim().is_empty() {
                    tail_lines.push(line.to_string());
                }
            }
        }
    }
    Some((header_line, tail_lines))
}

fn dsh_usage_from_event(ev: &Value) -> Option<&Value> {
    if let Some(u) = ev.pointer("/data/usage") {
        return Some(u);
    }
    if ev.pointer("/data/chunk/type").and_then(|v| v.as_str()) == Some("usage") {
        if let Some(u) = ev.pointer("/data/chunk/usage") {
            return Some(u);
        }
    }
    if let Some(stream) = ev.pointer("/data/stream").and_then(|v| v.as_array()) {
        for item in stream.iter().rev() {
            if item.get("type").and_then(|v| v.as_str()) == Some("chunk")
                && item.pointer("/chunk/type").and_then(|v| v.as_str()) == Some("usage")
            {
                if let Some(u) = item.pointer("/chunk/usage") {
                    return Some(u);
                }
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn parse_dsh_live_lines(
    header_line: Option<&str>,
    tail_lines: &[String],
    dir_name: &str,
    fallback_id: &str,
    mtime_ms: i64,
    birth_ms: i64,
    now_ms: i64,
    window_ms: i64,
) -> Option<LiveInput> {
    let mut header_model: Option<String> = None;
    let mut project = dir_name.to_string();
    let mut session_id = fallback_id.to_string();
    let mut started_ms = birth_ms;

    if let Some(first_line) = header_line {
        if let Ok(hv) = serde_json::from_str::<Value>(first_line) {
            if let Some(m) = hv.pointer("/data/model").and_then(|v| v.as_str()) {
                header_model = Some(normalize_display_model(m));
            }
            if let Some(cwd) = hv.get("cwd").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                project = path_basename(cwd);
            }
            if let Some(id) = hv.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                session_id = id.to_string();
            }
            if let Some(t) = hv
                .get("createdAt")
                .or_else(|| hv.get("time"))
                .and_then(|v| v.as_i64())
            {
                if t > 0 {
                    started_ms = if t < MIN_REASONABLE_TS_MS { t * 1000 } else { t };
                }
            }
        }
    }

    let mut model = header_model.clone();
    let mut model_from_event = false;
    let mut context_tokens: Option<u64> = None;
    let mut context_window: Option<u64> = None;
    let mut tps: Option<f64> = None;
    let mut last_substantive_ms: i64 = 0;
    let mut has_substantive_activity = false;
    let mut turn_ended = false;
    let mut saw_substantive_state = false;
    let gen_win_ms = (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64;

    for line in tail_lines.iter().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Value>(trimmed) else { continue };
        let ev_type = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let ev_time = ev.get("time").and_then(|v| v.as_i64()).map(|t| {
            if t < MIN_REASONABLE_TS_MS { t * 1000 } else { t }
        });

        let is_passive_config = matches!(
            ev_type,
            "session" | "model/selection" | "permission/preset" | "sandbox/mode" | "approval/policy"
        );
        let usage = dsh_usage_from_event(&ev);
        let is_substantive = !is_passive_config
            && (usage.is_some()
                || matches!(
                    ev_type,
                    "user/message"
                        | "assistant/message"
                        | "assistant/attempt"
                        | "assistant/chunk"
                        | "turn/start"
                        | "turn/end"
                        | "step/start"
                        | "step/end"
                        | "tool/call"
                        | "tool/result"
                        | "job/registered"
                        | "job/settled"
                ));

        if is_substantive {
            has_substantive_activity = true;
            if !saw_substantive_state {
                saw_substantive_state = true;
                turn_ended = ev_type == "turn/end";
            }
            if last_substantive_ms == 0 {
                if let Some(t) = ev_time {
                    last_substantive_ms = t;
                }
            }
        }

        if !model_from_event {
            if let Some(m) = ev
                .pointer("/data/message/source/model")
                .or_else(|| ev.pointer("/data/model"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                model = Some(normalize_display_model(m));
                model_from_event = true;
            }
        }
        if context_window.is_none() {
            if let Some(cw) = ev
                .pointer("/data/contextWindow")
                .or_else(|| ev.pointer("/data/maxTokens"))
                .or_else(|| ev.pointer("/data/header/config/contextWindow"))
                .and_then(|v| v.as_u64())
                .filter(|&w| w > 0)
            {
                context_window = Some(cw);
            }
        }
        if context_tokens.is_none() {
            if let Some(u) = usage {
                let tot = u.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0)
                    + u.get("cacheReadTokens").and_then(|v| v.as_u64()).unwrap_or(0)
                    + u.get("cacheWriteTokens").and_then(|v| v.as_u64()).unwrap_or(0)
                    + u.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
                if tot > 0 {
                    context_tokens = Some(tot);
                }
            }
        }
        if tps.is_none() {
            if let (Some(u), Some(stream)) = (usage, ev.pointer("/data/stream").and_then(|v| v.as_array())) {
                if stream.len() >= 2 {
                    let out_tok = u.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
                    let s0 = stream.first().and_then(|x| x.get("time")).and_then(|v| v.as_i64());
                    let s1 = stream
                        .last()
                        .and_then(|x| x.get("time"))
                        .and_then(|v| v.as_i64())
                        .or(ev_time);
                    if let (Some(t0), Some(t1)) = (s0, s1) {
                        let t0_ms = if t0 < MIN_REASONABLE_TS_MS { t0 * 1000 } else { t0 };
                        let t1_ms = if t1 < MIN_REASONABLE_TS_MS { t1 * 1000 } else { t1 };
                        if out_tok > 0 && t1_ms > t0_ms && now_ms - t1_ms <= gen_win_ms {
                            tps = clamp_live_tps(out_tok as f64, t1_ms - t0_ms);
                        }
                    }
                }
            }
        }
        if has_substantive_activity
            && last_substantive_ms > 0
            && model_from_event
            && context_tokens.is_some()
            && tps.is_some()
        {
            break;
        }
    }

    // 过滤从未产生真实对话/调用的空初始化会话
    if !has_substantive_activity {
        return None;
    }
    if last_substantive_ms > 0 && now_ms - last_substantive_ms > window_ms {
        return None;
    }
    let effective_ms = if last_substantive_ms > 0 {
        last_substantive_ms
    } else {
        mtime_ms
    };

    Some(LiveInput {
        id: session_id,
        provider: "dsh".to_string(),
        project,
        branch: None,
        model,
        context_tokens,
        context_window,
        started_ms,
        last_activity_ms: effective_ms,
        subagent_activity_ms: Vec::new(),
        subagent_models: Vec::new(),
        tokens_per_second: tps,
        turn_ended,
    })
}

struct ClaudeScan {
    session_id: String,
    cwd: String,
    is_sidechain: bool,
    branch: Option<String>,
    model: Option<String>,
    context_tokens: Option<u64>,
    context_window: Option<u64>,
    tokens_per_second: Option<f64>,
}

fn scan_claude_transcript(path: &Path) -> ClaudeScan {
    let mut res = ClaudeScan {
        session_id: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        cwd: String::new(),
        is_sidechain: false,
        branch: None,
        model: None,
        context_tokens: None,
        context_window: None,
        tokens_per_second: None,
    };
    let Some(text) = read_tail(path, TAIL_BYTES) else { return res };
    let mut needs_identity = true;
    let mut needs_usage = true;
    let mut latest_out: u64 = 0;
    let mut latest_end_ms: i64 = 0;
    let mut latest_start_ms: i64 = 0;
    let mut latest_msg_id: Option<String> = None;

    for line in text.lines().rev() {
        if !needs_identity && !needs_usage && latest_start_ms > 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else { continue };
        let entry_ms = entry.get("timestamp").and_then(|v| v.as_str()).and_then(parse_iso_ms);
        if needs_identity {
            if let Some(sid) = entry.get("sessionId").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                res.session_id = sid.to_string();
            }
            if let Some(cwd) = entry.get("cwd").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                res.cwd = cwd.to_string();
            }
            if entry.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
                res.is_sidechain = true;
            }
            if let Some(br) = entry.get("gitBranch").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                res.branch = Some(br.to_string());
            }
            if !res.cwd.is_empty() && res.branch.is_some() {
                needs_identity = false;
            }
        }

        let msg = entry.get("message").and_then(|v| v.as_object());
        let is_asst = msg
            .and_then(|m| m.get("role"))
            .and_then(|v| v.as_str())
            == Some("assistant");
        let usage = if is_asst {
            msg.and_then(|m| m.get("usage")).and_then(|v| v.as_object())
        } else {
            None
        };

        if !needs_usage {
            if latest_out > 0 && latest_start_ms == 0 {
                if let Some(ems) = entry_ms {
                    let msg_id = msg.and_then(|m| m.get("id")).and_then(|v| v.as_str());
                    // 同 message.id 的分片共享累计 output_tokens，必须跳过同一条消息的早期分片，回溯到消息开始前的上一事件
                    if is_asst && latest_msg_id.as_deref().is_some() && msg_id == latest_msg_id.as_deref() {
                        continue;
                    }
                    if ems < latest_end_ms {
                        latest_start_ms = ems;
                    }
                }
            }
            continue;
        }

        let Some(u) = usage else { continue };
        let inp = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let cr = u.get("cache_read_input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let cw = u.get("cache_creation_input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let out_t = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let ctx = inp + cr + cw + out_t;
        if ctx == 0 {
            continue;
        }
        res.context_tokens = Some(ctx);
        if let Some(m) = msg.and_then(|m| m.get("model")).and_then(|v| v.as_str()) {
            res.model = Some(normalize_display_model(m));
            res.context_window = reported_context_window(m, ctx);
        }
        if out_t > 0 {
            if let Some(ems) = entry_ms {
                latest_out = out_t;
                latest_end_ms = ems;
                latest_msg_id = msg
                    .and_then(|m| m.get("id"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
        }
        needs_usage = false;
    }

    if latest_out > 0 && latest_end_ms > latest_start_ms && latest_start_ms > 0 {
        res.tokens_per_second = clamp_live_tps(latest_out as f64, latest_end_ms - latest_start_ms);
    }
    res
}

fn walk_recent_jsonl(
    dir: &Path,
    now_ms: i64,
    window_ms: i64,
    max_depth: u32,
    out: &mut Vec<(PathBuf, i64, i64)>,
) {
    if max_depth == 0 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            walk_recent_jsonl(&path, now_ms, window_ms, max_depth - 1, out);
        } else if ft.is_file() {
            if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                if let Ok(meta) = entry.metadata() {
                    let (m, b) = file_times_ms(&meta);
                    if now_ms - m <= window_ms {
                        out.push((path, m, b));
                    }
                }
            }
        }
    }
}

fn build_live_sessions(inputs: Vec<LiveInput>, now_ms: i64, window_seconds: u64) -> LiveSessionsBlock {
    let window_ms = (window_seconds * 1000) as i64;
    let mut total_tps = 0.0_f64;
    let mut active_generating_count: u32 = 0;

    let mut sessions: Vec<LiveSession> = inputs
        .into_iter()
        .filter_map(|inp| {
            let mut last_ms = inp.last_activity_ms;
            for &sm in &inp.subagent_activity_ms {
                if sm > last_ms {
                    last_ms = sm;
                }
            }
            if last_ms <= 0 || now_ms - last_ms > window_ms {
                return None;
            }
            let live_subs = inp
                .subagent_activity_ms
                .iter()
                .filter(|&&sm| sm > 0 && now_ms - sm <= window_ms)
                .count() as u32;
            let mut uniq_models = Vec::new();
            let mut seen = HashSet::new();
            for m in inp.subagent_models {
                if !m.is_empty() && seen.insert(m.clone()) {
                    uniq_models.push(m);
                }
            }
            let idle_seconds = ((now_ms - last_ms).max(0) as u64 + 500) / 1000;
            let is_gen = idle_seconds <= LIVE_GENERATING_WINDOW_SECONDS;
            let raw_tps = inp
                .tokens_per_second
                .filter(|&v| v.is_finite() && v > 0.0)
                .map(|v| (v * 10.0).round() / 10.0);
            if is_gen {
                active_generating_count += 1;
                if let Some(t) = raw_tps {
                    total_tps += t;
                }
            }
            Some(LiveSession {
                id: inp.id,
                provider: inp.provider,
                project: inp.project,
                branch: inp.branch,
                model: inp.model,
                context_tokens: inp.context_tokens,
                context_window: inp.context_window,
                started_at: epoch_ms_to_iso(inp.started_ms),
                last_activity_at: epoch_ms_to_iso(last_ms),
                last_activity_ms: last_ms,
                idle_seconds,
                subagent_count: if live_subs > 0 { Some(live_subs) } else { None },
                subagent_models: if live_subs > 0 && !uniq_models.is_empty() {
                    Some(uniq_models)
                } else {
                    None
                },
                tokens_per_second: if is_gen { raw_tps } else { None },
            })
        })
        .collect();

    sessions.sort_by(|a, b| b.last_activity_ms.cmp(&a.last_activity_ms));
    let rounded_total = (total_tps * 10.0).round() / 10.0;

    LiveSessionsBlock {
        window_seconds,
        sessions,
        total_tokens_per_second: if rounded_total > 0.0 {
            Some(rounded_total)
        } else {
            None
        },
        active_generating_count: if active_generating_count > 0 {
            Some(active_generating_count)
        } else {
            None
        },
    }
}

/// 过滤目录监听事件路径：
/// - 常规会话目录下忽略 SQLite 读锁 `-shm`；
/// - `~/.codex` 顶层目录仅放行随轮次实时推进的 SQLite 状态/历史库（防 Windows NTFS 持句柄写 rollout 冻结 mtime 漏唤醒），
///   严格过滤 `logs_*`、`.codex-global-state.*`、`models_cache.json` 等空闲噪音，保证空闲零唤醒。
fn is_relevant_watcher_path(path: &Path, codex_homes: &[PathBuf]) -> bool {
    let s = path.to_string_lossy();
    if s.ends_with("-shm") {
        return false;
    }
    if let Some(parent) = path.parent() {
        if codex_homes.iter().any(|home| home.as_path() == parent) {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let is_turn_db = name.starts_with("state_")
                || name.starts_with("thread_history_")
                || name.starts_with("turn_metadata_");
            return is_turn_db && (name.ends_with(".sqlite") || name.ends_with(".sqlite-wal"));
        }
    }
    true
}

/// 启动 Windows ReadDirectoryChangesW 文件监听：检测到活跃会话写入立即置脏标志，实现 < 250ms 实时唤醒
pub fn start_session_watchers(
    live_dirty: Arc<AtomicBool>,
    overview_dirty: Arc<AtomicBool>,
) -> Option<notify::RecommendedWatcher> {
    let home = home_dir();
    let mut codex_homes = vec![home.join(".codex")];
    if let Some(codex_home) = std::env::var_os("CODEX_HOME") {
        let p = PathBuf::from(codex_home);
        if !codex_homes.contains(&p) {
            codex_homes.push(p);
        }
    }

    let mut roots = vec![
        home.join(".gemini").join("antigravity").join("conversations"),
        home.join(".gemini").join("antigravity").join("brain"),
        home.join(".gemini").join("antigravity-cli").join("conversations"),
        home.join(".gemini").join("antigravity-ide").join("conversations"),
        home.join(".claude").join("projects"),
        home.join(".dsh").join("sessions"),
        home.join(".kimi").join("sessions"),
        home.join(".zcode").join("cli").join("db"),
    ];
    for ch in &codex_homes {
        roots.push(ch.join("sessions"));
    }

    let ld = live_dirty.clone();
    let od = overview_dirty.clone();
    let watch_codex_homes = codex_homes.clone();
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        let Ok(ev) = res else { return };
        if matches!(ev.kind, EventKind::Access(_)) {
            return;
        }
        let relevant = ev
            .paths
            .iter()
            .any(|p| is_relevant_watcher_path(p, &watch_codex_homes));
        if relevant {
            ld.store(true, Ordering::Release);
            od.store(true, Ordering::Release);
        }
    })
    .ok()?;

    let mut armed = 0usize;
    for root in roots {
        if root.is_dir() && watcher.watch(&root, RecursiveMode::Recursive).is_ok() {
            armed += 1;
        }
    }
    // 非递归监听 .codex 顶层状态/历史库，兜底 Windows NTFS 持句柄写 rollout 不触发目录 mtime 变更的情况
    for ch in codex_homes {
        if ch.is_dir() && watcher.watch(&ch, RecursiveMode::NonRecursive).is_ok() {
            armed += 1;
        }
    }
    if armed > 0 { Some(watcher) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_tps_safely() {
        assert_eq!(clamp_live_tps(100.0, 1000), Some(100.0));
        assert_eq!(clamp_live_tps(5000.0, 1000), Some(2000.0));
        assert_eq!(clamp_live_tps(10.0, 100), None);
        assert_eq!(clamp_live_tps(0.0, 1000), None);
    }

    #[test]
    fn builds_live_sessions_summing_generating_tps() {
        let now = 1_700_000_000_000;
        let block = build_live_sessions(
            vec![
                LiveInput {
                    id: "a".into(),
                    provider: "antigravity".into(),
                    project: "antigravity".into(),
                    branch: None,
                    model: Some("Gemini 4 Helium".into()),
                    context_tokens: Some(12000),
                    context_window: Some(1_000_000),
                    started_ms: now - 30_000,
                    last_activity_ms: now - 2_000,
                    subagent_activity_ms: vec![],
                    subagent_models: vec![],
                    tokens_per_second: Some(145.6),
                    turn_ended: false,
                },
                LiveInput {
                    id: "b".into(),
                    provider: "claude".into(),
                    project: "codeburn".into(),
                    branch: Some("main".into()),
                    model: Some("claude-sonnet-4-6".into()),
                    context_tokens: Some(40000),
                    context_window: Some(200_000),
                    started_ms: now - 120_000,
                    last_activity_ms: now - 45_000, // 等待态，不计入实时生成总速
                    subagent_activity_ms: vec![],
                    subagent_models: vec![],
                    tokens_per_second: Some(80.0),
                    turn_ended: false,
                },
            ],
            now,
            LIVE_WINDOW_SECONDS,
        );
        assert_eq!(block.sessions.len(), 2);
        assert_eq!(block.active_generating_count, Some(1));
        assert_eq!(block.total_tokens_per_second, Some(145.6));
        assert_eq!(block.sessions[0].tokens_per_second, Some(145.6));
        assert_eq!(block.sessions[1].tokens_per_second, None);
    }

    #[test]
    fn agy_stream_sample_does_not_swallow_short_intervals_or_reset_stall() {
        let t0 = 1_700_000_000_000;
        let (_, s0, _) = advance_agy_stream_sample(None, 10, 500, t0 - 1000, t0);
        // 180ms 间隔增长 400B：< 250ms 不吞字节，保持 anchor_bytes = 500, anchor_at_ms = t0
        let (_, s1, _) = advance_agy_stream_sample(Some(&s0), 10, 900, t0 - 1000, t0 + 180);
        assert_eq!(s1.anchor_bytes, 500);
        assert_eq!(s1.anchor_at_ms, t0);
        // 再过 180ms（总 360ms）再增 400B -> 总增 800B / 4.0 = 200 tok / 0.36s ≈ 555.6 tok/s
        let (tps2, s2, _) = advance_agy_stream_sample(Some(&s1), 10, 1300, t0 - 1000, t0 + 360);
        assert!(tps2.unwrap_or(0.0) > 400.0);
        assert_eq!(s2.anchor_bytes, 1300);
        assert_eq!(s2.anchor_at_ms, t0 + 360);
        // 空轮询 500ms 后不修改 anchor_at_ms 与 last_progress_at_ms，仍短暂保持平滑值
        let (tps3, s3, _) = advance_agy_stream_sample(Some(&s2), 10, 1300, t0 - 1000, t0 + 860);
        assert_eq!(tps3, tps2);
        assert_eq!(s3.last_progress_at_ms, t0 + 360);
        // 停滞超过 6000ms 必须过期归零（不再永不过期）
        let (tps4, _, _) = advance_agy_stream_sample(Some(&s3), 10, 1300, t0 - 1000, t0 + 7000);
        assert_eq!(tps4, None);
    }

    #[test]
    fn codex_tail_uses_token_usage_record_and_step_boundaries() {
        let tail = [
            r#"{"timestamp":"2026-12-28T03:16:41.164Z","type":"response_item","payload":{"type":"custom_tool_call_output"}}"#,
            r#"{"timestamp":"2026-12-28T03:16:41.166Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"output_tokens":142,"total_tokens":54571}}}}"#,
            r#"{"timestamp":"2026-12-28T03:16:47.674Z","type":"event_msg","payload":{"type":"item_completed"}}"#,
            r#"{"timestamp":"2026-12-28T03:16:47.678Z","type":"response_item","payload":{"type":"message","role":"assistant"}}"#,
            r#"{"timestamp":"2026-12-28T03:16:47.680Z","type":"token_usage_record","payload":{"model":"gpt-6.3-astra","usage":{"output_tokens":204,"total_tokens":54897}}}"#,
            r#"{"timestamp":"2026-12-28T03:16:47.681Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"output_tokens":204,"total_tokens":54897}}}}"#,
            r#"{"timestamp":"2026-12-28T03:16:47.707Z","type":"event_msg","payload":{"type":"task_complete"}}"#,
        ]
        .join("\n");
        let parsed = parse_codex_tail(&tail);
        assert!(parsed.turn_ended);
        assert_eq!(parsed.model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(parsed.context_tokens, Some(54897));
        // 204 tok / 6.514s ≈ 31.3 tok/s
        let tps = parsed.tps.expect("expected valid codex tps");
        assert!((tps - 31.3).abs() < 0.5, "got {tps}");
    }

    #[test]
    fn dsh_filters_empty_sessions_ignores_model_selection_and_drops_exited_process() {
        let now = 1_798_429_300_000i64;
        let window_ms = 600_000i64;
        let empty_lines = vec![
            r#"{"type":"session","id":"s-empty","cwd":"F:\\WorkSpace\\FitX_Games"}"#.to_string(),
            format!(r#"{{"type":"permission/preset","time":{}}}"#, now - 10_000),
            format!(r#"{{"type":"model/selection","time":{}}}"#, now - 5_000),
        ];
        assert!(parse_dsh_live_lines(
            Some(&empty_lines[0]),
            &empty_lines,
            "FitX_Games",
            "s-empty",
            now - 5_000,
            now - 10_000,
            now,
            window_ms
        )
        .is_none());

        let active_lines = vec![
            r#"{"type":"session","id":"s-real","cwd":"F:\\WorkSpace\\DSH_test","createdAt":1798428000000}"#.to_string(),
            format!(
                r#"{{"type":"assistant/attempt","time":{},"data":{{"model":"deepseek-flash","stream":[{{"type":"chunk","time":{}}},{{"type":"chunk","time":{},"chunk":{{"type":"usage","usage":{{"inputTokens":1000,"outputTokens":500}}}}}}]}}}}"#,
                now - 5_000,
                now - 10_000,
                now - 5_000
            ),
            format!(r#"{{"type":"turn/end","time":{}}}"#, now - 4_900),
            format!(r#"{{"type":"model/selection","time":{}}}"#, now - 1_000),
        ];
        let inp = parse_dsh_live_lines(
            Some(&active_lines[0]),
            &active_lines,
            "DSH_test",
            "s-real",
            now - 1_000,
            now - 100_000,
            now,
            window_ms,
        )
        .expect("real dsh session");
        assert!(inp.turn_ended);
        assert_eq!(inp.last_activity_ms, now - 4_900); // 忽略 model/selection 时间
        assert_eq!(inp.tokens_per_second, Some(100.0)); // usageFromStream 生效

        // 进程未运行时，已 turn_ended 的 dsh 会话立即清除
        let mut list = vec![inp];
        let empty_procs = HashSet::new();
        filter_exited_provider_sessions(&mut list, &empty_procs, now);
        assert!(list.is_empty());
    }

    #[test]
    fn resolves_accurate_context_windows_for_codex_dsh_and_glm() {
        // Codex 日志自带 model_context_window 时直接使用权威值（258400，而非瞎猜 200000）
        let codex_tail = [
            r#"{"timestamp":"2026-12-28T03:16:47.680Z","type":"token_usage_record","payload":{"model":"gpt-6.3-astra","usage":{"output_tokens":204,"total_tokens":78712}}}"#,
            r#"{"timestamp":"2026-12-28T03:16:47.681Z","type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":258400,"last_token_usage":{"output_tokens":204,"total_tokens":78712}}}}"#,
        ]
        .join("\n");
        let parsed = parse_codex_tail(&codex_tail);
        assert_eq!(parsed.context_tokens, Some(78712));
        assert_eq!(parsed.context_window, Some(258400));

        // DeepSeek V4 / Flash 系列按 1M 窗口计算（492K 约 49%，不再按 128K 截断成 100%）
        assert_eq!(reported_context_window("deepseek-flash", 492_872), Some(1_000_000));
        assert_eq!(reported_context_window("deepseek-v4.1-flash", 121_353), Some(1_000_000));
        assert_eq!(reported_context_window("deepseek-chat", 60_000), Some(128_000));
        // GLM-5.4 默认 200K，超出时自动上浮防止假 100%
        assert_eq!(reported_context_window("GLM-5.4", 58_250), Some(200_000));
        assert_eq!(reported_context_window("GLM-5.4", 260_000), Some(1_000_000));

        // Antigravity executor_metadata protobuf 路径 #10.#2.#5 = 512000（varint: 0x80, 0xa0, 0x1f）
        // f5: tag 0x28, value 512000 (0x80 0xa0 0x1f) -> 4 bytes
        // f2: tag 0x12, len 4 -> 6 bytes
        // f10: tag 0x52, len 6 -> 8 bytes
        let exec_pb = [0x52u8, 6, 0x12, 4, 0x28, 0x80, 0xa0, 0x1f];
        assert_eq!(parse_agy_executor_context_window(&exec_pb), Some(512_000));
    }

    #[test]
    fn parses_agy_trajectory_workspace_and_branch_variants() {
        fn pb_bytes(field: u64, data: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut tag = (field << 3) | 2;
            while tag >= 0x80 {
                out.push(((tag & 0x7f) as u8) | 0x80);
                tag >>= 7;
            }
            out.push(tag as u8);
            let mut len = data.len() as u64;
            while len >= 0x80 {
                out.push(((len & 0x7f) as u8) | 0x80);
                len >>= 7;
            }
            out.push(len as u8);
            out.extend_from_slice(data);
            out
        }

        // 1. 含空格编码 URI + Git 分支
        let mut ws1 = Vec::new();
        ws1.extend(pb_bytes(1, b"file:///d:/program%20files/CodeBurn"));
        ws1.extend(pb_bytes(4, b"main"));
        let blob1 = pb_bytes(1, &ws1);
        assert_eq!(
            parse_agy_trajectory_workspace(&blob1),
            (Some("CodeBurn".into()), Some("main".into()))
        );

        // 2. 中文 UTF-8 URL 编码 + 无分支 + 多工作区
        let mut ws_cn = Vec::new();
        ws_cn.extend(pb_bytes(1, b"file:///f:/WorkSpace/%E6%B5%8B%E8%AF%95%E9%A1%B9%E7%9B%AE"));
        let mut ws_second = Vec::new();
        ws_second.extend(pb_bytes(1, b"file:///f:/WorkSpace/SocialProject"));
        let mut blob_multi = pb_bytes(1, &ws_cn);
        blob_multi.extend(pb_bytes(1, &ws_second));
        assert_eq!(
            parse_agy_trajectory_workspace(&blob_multi),
            (Some("测试项目 +1".into()), None)
        );

        // 3. 仅顶层 #7 兜底 URI
        let blob_f7 = pb_bytes(7, b"file:///f%3A/WorkSpace/FitX_Games");
        assert_eq!(
            parse_agy_trajectory_workspace(&blob_f7),
            (Some("FitX_Games".into()), None)
        );

        // 4. 项目外会话（#18 = outside-of-project）
        let blob_outside = pb_bytes(18, b"outside-of-project");
        assert_eq!(
            parse_agy_trajectory_workspace(&blob_outside),
            (Some("无工作区".into()), None)
        );

        // 5. 端到端 SQLite：executor_metadata 为空时仍可独立提取 trajectory_metadata_blob
        let tmp_db = std::env::temp_dir().join(format!(
            "codeburn-agy-ws-test-{}.db",
            std::process::id()
        ));
        let _ = fs::remove_file(&tmp_db);
        {
            let conn = Connection::open(&tmp_db).expect("create test sqlite");
            conn.execute_batch(
                "CREATE TABLE executor_metadata (idx INTEGER PRIMARY KEY, data BLOB);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);",
            )
            .expect("create schema");
            conn.execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                [&blob1],
            )
            .expect("insert metadata");
        }
        let mut eng = NativeLiveEngine::new();
        let meta = eng.lookup_agy_db_meta(&tmp_db, "antigravity:test", 12345);
        assert_eq!(meta.context_window, None);
        assert_eq!(meta.project.as_deref(), Some("CodeBurn"));
        assert_eq!(meta.branch.as_deref(), Some("main"));
        let _ = fs::remove_file(&tmp_db);
    }

    #[test]
    fn codex_watcher_filter_accepts_turn_dbs_and_rejects_idle_noise() {
        let codex_home = PathBuf::from(r"C:\Users\Test\.codex");
        let homes = vec![codex_home.clone()];

        // 放行会随 Codex 轮次推进的 SQLite/WAL 文件与 sessions 下的 rollout
        assert!(is_relevant_watcher_path(&codex_home.join("state_5.sqlite"), &homes));
        assert!(is_relevant_watcher_path(&codex_home.join("state_5.sqlite-wal"), &homes));
        assert!(is_relevant_watcher_path(&codex_home.join("thread_history_1.sqlite"), &homes));
        assert!(is_relevant_watcher_path(&codex_home.join("turn_metadata_1.sqlite-wal"), &homes));
        assert!(is_relevant_watcher_path(
            &codex_home.join("sessions").join("2026").join("12").join("29").join("rollout-test.jsonl"),
            &homes
        ));

        // 过滤高频噪音与只读锁文件，防止空闲时误唤醒
        assert!(!is_relevant_watcher_path(&codex_home.join("state_5.sqlite-shm"), &homes));
        assert!(!is_relevant_watcher_path(&codex_home.join("logs_2.sqlite-wal"), &homes));
        assert!(!is_relevant_watcher_path(&codex_home.join(".codex-global-state.sqlite"), &homes));
        assert!(!is_relevant_watcher_path(&codex_home.join("models_cache.json"), &homes));
    }
}
