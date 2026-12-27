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
use crate::win_util::home_dir;

pub const LIVE_WINDOW_SECONDS: u64 = 600;
pub const LIVE_GENERATING_WINDOW_SECONDS: u64 = 15;
const TAIL_BYTES: u64 = 128 * 1024;
const AGY_STREAM_BYTES_PER_TOKEN: f64 = 6.8;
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

fn reported_context_window(model: &str, context_tokens: u64) -> Option<u64> {
    let m = model.to_lowercase();
    if m.contains("gemini") {
        return Some(1_000_000);
    }
    if m.contains("claude") {
        return Some(if context_tokens > 220_000 { 1_000_000 } else { 200_000 });
    }
    if m.contains("gpt-5") || m.contains("o3") || m.contains("o4") || m.contains("codex") {
        return Some(200_000);
    }
    if m.contains("deepseek") {
        return Some(128_000);
    }
    if context_tokens > 0 {
        Some(200_000)
    } else {
        None
    }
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

/// 从 Antigravity SQLite steps.metadata protobuf 提取 field 1 开始时间戳（支持 varint / ISO / Timestamp submessage）
fn read_step_start_ms_from_metadata(buf: &[u8]) -> i64 {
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
                if field_num == 1 {
                    let n = v as i64;
                    return if n < MIN_REASONABLE_TS_MS { n * 1000 } else { n };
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
                if field_num == 1 {
                    if let Ok(as_text) = std::str::from_utf8(slice) {
                        if let Some(ms) = parse_iso_ms(as_text) {
                            return ms;
                        }
                    }
                    // Timestamp submessage: field 1 = seconds, field 2 = nanos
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
                                sub_off = sn2 + sl as usize;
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
                }
            }
            1 => offset += 8,
            5 => offset += 4,
            _ => break,
        }
    }
    0
}

#[derive(Debug, Clone)]
struct AgyStreamSample {
    step_idx: i64,
    payload_bytes: i64,
    sampled_at_ms: i64,
    smoothed_tps: f64,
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
}

/// 高性能纯原生实时会话与速度采集器（全进程内运行，无 Node 子进程，单次采集 ~2–15ms）
pub struct NativeLiveEngine {
    home: PathBuf,
    agy_samples: HashMap<String, AgyStreamSample>,
    agy_model_cache: HashMap<String, String>,
    agy_model_cache_stamp: Option<(i64, u64)>,
}

impl NativeLiveEngine {
    pub fn new() -> Self {
        Self {
            home: home_dir(),
            agy_samples: HashMap::new(),
            agy_model_cache: HashMap::new(),
            agy_model_cache_stamp: None,
        }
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
        self.agy_samples.retain(|_, v| now_ms - v.sampled_at_ms <= 60_000);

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

    fn measure_agy_streaming_tps(&mut self, db_path: &Path, key: &str, now_ms: i64) -> Option<f64> {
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
        if status != 2 {
            self.agy_samples.remove(key);
            return None;
        }

        let mut tps: Option<f64> = None;
        if let Some(prev) = self.agy_samples.get(key) {
            if prev.step_idx == idx {
                let dt_ms = now_ms - prev.sampled_at_ms;
                let delta_bytes = plen - prev.payload_bytes;
                if delta_bytes > 0 && dt_ms >= 220 {
                    if let Some(instant) = clamp_live_tps(delta_bytes as f64 / AGY_STREAM_BYTES_PER_TOKEN, dt_ms) {
                        tps = Some(if prev.smoothed_tps > 0.0 {
                            ((prev.smoothed_tps * 0.35 + instant * 0.65) * 10.0).round() / 10.0
                        } else {
                            instant
                        });
                    }
                } else if prev.smoothed_tps > 0.0 && dt_ms <= 6000 {
                    tps = Some(prev.smoothed_tps);
                }
            }
        }

        if tps.is_none() && plen > 64 {
            if let Some(mb) = meta_bytes.as_deref() {
                let start_ms = read_step_start_ms_from_metadata(mb);
                if start_ms > 0 && now_ms > start_ms {
                    tps = clamp_live_tps(plen as f64 / AGY_STREAM_BYTES_PER_TOKEN, now_ms - start_ms);
                }
            }
        }

        let prev_smooth = self.agy_samples.get(key).map(|p| p.smoothed_tps).unwrap_or(0.0);
        if plen > 0 || prev_smooth > 0.0 {
            self.agy_samples.insert(
                key.to_string(),
                AgyStreamSample {
                    step_idx: idx,
                    payload_bytes: plen,
                    sampled_at_ms: now_ms,
                    smoothed_tps: tps.unwrap_or(prev_smooth),
                },
            );
        }

        tps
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
                let cascade_id = if let Some(s) = name.strip_suffix(".db-wal") {
                    s
                } else if let Some(s) = name.strip_suffix(".db-shm") {
                    s
                } else if let Some(s) = name.strip_suffix(".db") {
                    s
                } else if let Some(s) = name.strip_suffix(".pb") {
                    s
                } else {
                    continue;
                };
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_file() {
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
            let mut tokens_per_second: Option<f64> = None;
            let last_activity_ms = cand.mtime_ms.max(t_mtime_ms);

            if let Some(tail) = read_tail(&transcript_path, TAIL_BYTES) {
                let mut next_step_ms: Option<i64> = None;
                for line in tail.lines().rev() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(rec) = serde_json::from_str::<Value>(trimmed) else { continue };
                    let created_ms = rec.get("created_at").and_then(|v| v.as_str()).and_then(parse_iso_ms);
                    if model.is_none() {
                        if let Some(m) = rec.get("model").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                            model = Some(normalize_display_model(m));
                        }
                    }
                    if context_tokens.is_none() {
                        if let Some(inp) = rec.get("input_tokens").and_then(|v| v.as_u64()) {
                            let cache = rec.get("cache_read_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                            let out_t = rec.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                            if inp + cache + out_t > 0 {
                                context_tokens = Some(inp + cache + out_t);
                            }
                        }
                    }
                    if tokens_per_second.is_none()
                        && rec.get("type").and_then(|v| v.as_str()) == Some("PLANNER_RESPONSE")
                    {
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
                                if end_ms > c_ms {
                                    tokens_per_second = clamp_live_tps(out_tok as f64, end_ms - c_ms);
                                }
                            }
                        }
                    }
                    if let Some(c_ms) = created_ms {
                        next_step_ms = Some(c_ms);
                    }
                    if model.is_some() && context_tokens.is_some() && tokens_per_second.is_some() {
                        break;
                    }
                }
            }

            if now_ms - last_activity_ms <= (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64 {
                let db_path = self
                    .home
                    .join(".gemini")
                    .join(cand.dir_name)
                    .join("conversations")
                    .join(format!("{}.db", cand.id));
                if let Some(streaming_tps) = self.measure_agy_streaming_tps(&db_path, &key, now_ms) {
                    tokens_per_second = Some(streaming_tps);
                }
            }

            if model.is_none() {
                model = self.lookup_cached_agy_model(&cand.id);
            }

            let context_window = match (&model, context_tokens) {
                (Some(m), Some(ctx)) => reported_context_window(m, ctx),
                _ => None,
            };

            out.push(LiveInput {
                id: cand.id,
                provider: "antigravity".to_string(),
                project: cand.project_label.to_string(),
                branch: None,
                model,
                context_tokens,
                context_window,
                started_ms: cand.birth_ms,
                last_activity_ms,
                subagent_activity_ms: Vec::new(),
                subagent_models: Vec::new(),
                tokens_per_second,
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
                },
            );
        }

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
                        let parent_active =
                            now_ms - parent.last_activity_ms <= (LIVE_GENERATING_WINDOW_SECONDS * 1000) as i64;
                        let base = if parent_active {
                            parent.tokens_per_second.unwrap_or(0.0)
                        } else {
                            0.0
                        };
                        parent.tokens_per_second = Some(((base + sc_tps) * 10.0).round() / 10.0);
                    }
                }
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
        for offset in [0i64, 1i64] {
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

                let mut model: Option<String> = None;
                let mut context_tokens: Option<u64> = None;
                let mut tail_ts_ms: i64 = 0;
                let mut latest_out: u64 = 0;
                let mut latest_end_ms: i64 = 0;
                let mut latest_start_ms: i64 = 0;

                for line in tail.lines().rev() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(rec) = serde_json::from_str::<Value>(trimmed) else { continue };
                    let parsed_ts = rec.get("timestamp").and_then(|v| v.as_str()).and_then(parse_iso_ms);
                    if tail_ts_ms == 0 {
                        if let Some(ts) = parsed_ts {
                            tail_ts_ms = ts;
                        }
                    }
                    if model.is_none() {
                        if let Some(m) = rec
                            .pointer("/payload/model")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            model = Some(normalize_display_model(m));
                        }
                    }
                    if context_tokens.is_none() {
                        if let Some(tot) = rec
                            .pointer("/payload/info/last_token_usage/total_tokens")
                            .and_then(|v| v.as_u64())
                        {
                            context_tokens = Some(tot);
                        }
                    }
                    if latest_out == 0
                        && rec.pointer("/payload/type").and_then(|v| v.as_str()) == Some("token_count")
                    {
                        if let (Some(o), Some(ts)) = (
                            rec.pointer("/payload/info/last_token_usage/output_tokens")
                                .and_then(|v| v.as_u64()),
                            parsed_ts,
                        ) {
                            if o > 0 {
                                latest_out = o;
                                latest_end_ms = ts;
                            }
                        }
                    } else if latest_out > 0 && latest_start_ms == 0 {
                        if let Some(ts) = parsed_ts {
                            if ts < latest_end_ms {
                                latest_start_ms = ts;
                            }
                        }
                    }
                    if tail_ts_ms > 0 && model.is_some() && context_tokens.is_some() && latest_start_ms > 0 {
                        break;
                    }
                }

                let last_activity_ms = mtime_ms.max(tail_ts_ms);
                if now_ms - last_activity_ms > window_ms {
                    continue;
                }

                let tps = if latest_out > 0 && latest_end_ms > latest_start_ms && latest_start_ms > 0 {
                    clamp_live_tps(latest_out as f64, latest_end_ms - latest_start_ms)
                } else {
                    None
                };

                let mut project = "codex".to_string();
                let mut id = name.trim_end_matches(".jsonl").to_string();
                if let Some(head) = read_head(&path, 4096) {
                    if let Some(first) = head.lines().next() {
                        if let Ok(v) = serde_json::from_str::<Value>(first) {
                            if let Some(sid) = v.pointer("/payload/id").and_then(|x| x.as_str()) {
                                id = sid.to_string();
                            }
                            if let Some(cwd) = v.pointer("/payload/cwd").and_then(|x| x.as_str()) {
                                project = path_basename(cwd);
                            }
                        }
                    }
                }

                let context_window = match (&model, context_tokens) {
                    (Some(m), Some(ctx)) => reported_context_window(m, ctx),
                    _ => None,
                };

                out.push(LiveInput {
                    id,
                    provider: "codex".to_string(),
                    project,
                    branch: None,
                    model,
                    context_tokens,
                    context_window,
                    started_ms: birth_ms,
                    last_activity_ms,
                    subagent_activity_ms: Vec::new(),
                    subagent_models: Vec::new(),
                    tokens_per_second: tps,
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
                    let compressed = fname.ends_with(".zstd");
                    let base = fname.trim_end_matches(".zstd");
                    if !base.starts_with("session") || !base.ends_with(".jsonl") {
                        continue;
                    }
                    let ver: u32 = base
                        .trim_start_matches("session")
                        .trim_end_matches(".jsonl")
                        .trim_start_matches(['.', '-', '_', 'v'])
                        .parse()
                        .unwrap_or(1);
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
                let text = if compressed {
                    File::open(&file_path)
                        .ok()
                        .and_then(|f| zstd::decode_all(f).ok())
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                } else {
                    read_tail(&file_path, TAIL_BYTES)
                };
                let Some(content) = text else { continue };

                let mut header_model: Option<String> = None;
                let mut project = dir_name.clone();
                let mut session_id = sname.trim_start_matches("session-").to_string();
                let mut started_ms = birth_ms;

                if let Some(first_line) = content.lines().next() {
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
                        if let Some(t) = hv.get("time").and_then(|v| v.as_i64()) {
                            if t > 0 {
                                started_ms = if t < MIN_REASONABLE_TS_MS { t * 1000 } else { t };
                            }
                        }
                    }
                }

                let mut model = header_model.clone();
                let mut context_tokens: Option<u64> = None;
                let mut tps: Option<f64> = None;
                let mut last_event_ms: i64 = 0;

                for line in content.lines().rev() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(ev) = serde_json::from_str::<Value>(trimmed) else { continue };
                    let ev_time = ev.get("time").and_then(|v| v.as_i64()).map(|t| {
                        if t < MIN_REASONABLE_TS_MS { t * 1000 } else { t }
                    });
                    if last_event_ms == 0 {
                        if let Some(t) = ev_time {
                            last_event_ms = t;
                        }
                    }
                    if model == header_model {
                        if let Some(m) = ev
                            .pointer("/data/message/source/model")
                            .or_else(|| ev.pointer("/data/model"))
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            model = Some(normalize_display_model(m));
                        }
                    }
                    let usage = ev.pointer("/data/usage").or_else(|| {
                        if ev.pointer("/data/chunk/type").and_then(|v| v.as_str()) == Some("usage") {
                            ev.pointer("/data/chunk/usage")
                        } else {
                            None
                        }
                    });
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
                                    if out_tok > 0 && t1_ms > t0_ms && now_ms - t1_ms <= window_ms {
                                        tps = clamp_live_tps(out_tok as f64, t1_ms - t0_ms);
                                    }
                                }
                            }
                        }
                    }
                    if last_event_ms > 0 && model.is_some() && context_tokens.is_some() && tps.is_some() {
                        break;
                    }
                }

                // 严格校验内部事件时间戳，过滤旧文件 mtime 误报
                if last_event_ms > 0 && now_ms - last_event_ms > window_ms {
                    continue;
                }
                let effective_ms = if last_event_ms > 0 { last_event_ms } else { mtime_ms };
                let context_window = match (&model, context_tokens) {
                    (Some(m), Some(ctx)) => reported_context_window(m, ctx),
                    _ => None,
                };

                out.push(LiveInput {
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
                });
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
                if let Some(tail) = read_tail(&agents_dir.join("main").join("wire.jsonl"), TAIL_BYTES) {
                    for line in tail.lines().rev() {
                        let Ok(rec) = serde_json::from_str::<Value>(line) else { continue };
                        match rec.get("type").and_then(|v| v.as_str()) {
                            Some("llm.request") if model.is_none() => {
                                model = rec.get("model").and_then(|v| v.as_str()).map(normalize_display_model);
                                ctx_win = rec.get("maxTokens").and_then(|v| v.as_u64());
                            }
                            Some("token_counting.measured") if ctx_tok.is_none() => {
                                ctx_tok = rec.get("tokens").and_then(|v| v.as_u64());
                            }
                            _ => {}
                        }
                        if model.is_some() && ctx_tok.is_some() {
                            break;
                        }
                    }
                }
                if ctx_tok.is_none() || ctx_win.is_none() {
                    ctx_tok = None;
                    ctx_win = None;
                }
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
                    tokens_per_second: None,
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
        for row in rows.flatten() {
            let (id, directory, time_created, time_updated) = row;
            let mut usage_stmt = match conn.prepare(
                "SELECT model_id, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens, started_at, completed_at \
                 FROM model_usage WHERE session_id = ?1 ORDER BY started_at DESC, id DESC LIMIT 5",
            ) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let usage_rows: Vec<(String, u64, u64, u64, u64, i64, Option<i64>)> = usage_stmt
                .query_map([&id], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                        r.get::<_, Option<i64>>(1)?.unwrap_or(0).max(0) as u64,
                        r.get::<_, Option<i64>>(2)?.unwrap_or(0).max(0) as u64,
                        r.get::<_, Option<i64>>(3)?.unwrap_or(0).max(0) as u64,
                        r.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as u64,
                        r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                        r.get::<_, Option<i64>>(6)?,
                    ))
                })
                .ok()
                .map(|it| it.flatten().collect())
                .unwrap_or_default();

            let latest_any = usage_rows.first();
            let latest_nz = usage_rows
                .iter()
                .find(|r| r.1 > 0 || r.2 > 0 || r.3 > 0)
                .or(latest_any);
            let usage_ms = latest_any.map(|r| r.6.unwrap_or(r.5)).unwrap_or(0);
            let last_activity_ms = time_updated.max(usage_ms);
            if now_ms - last_activity_ms > window_ms {
                continue;
            }
            let (model, context_tokens, tps) = if let Some(r) = latest_nz {
                let m = if r.0.is_empty() { None } else { Some(normalize_display_model(&r.0)) };
                let tot = r.1.max(r.3) + r.2 + r.4;
                let end_at = r.6.unwrap_or(now_ms);
                let speed = if r.2 > 0 && r.5 > 0 && end_at > r.5 {
                    clamp_live_tps(r.2 as f64, end_at - r.5)
                } else {
                    None
                };
                (m, if tot > 0 { Some(tot) } else { None }, speed)
            } else {
                (None, None, None)
            };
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
                context_window: None,
                started_ms: if time_created > 0 { time_created } else { last_activity_ms },
                last_activity_ms,
                subagent_activity_ms: Vec::new(),
                subagent_models: Vec::new(),
                tokens_per_second: tps,
            });
        }
    }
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
    let mut prev_entry_ms: i64 = 0;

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
                    if is_asst && latest_msg_id.as_deref().is_some() && msg_id == latest_msg_id.as_deref() {
                        prev_entry_ms = ems;
                    } else {
                        latest_start_ms = if prev_entry_ms > 0 && prev_entry_ms < latest_end_ms {
                            prev_entry_ms
                        } else {
                            ems
                        };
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

/// 启动 Windows ReadDirectoryChangesW 文件监听：检测到活跃会话写入立即置脏标志，实现 < 250ms 实时唤醒
pub fn start_session_watchers(
    live_dirty: Arc<AtomicBool>,
    overview_dirty: Arc<AtomicBool>,
) -> Option<notify::RecommendedWatcher> {
    let home = home_dir();
    let mut roots = vec![
        home.join(".gemini").join("antigravity").join("conversations"),
        home.join(".gemini").join("antigravity").join("brain"),
        home.join(".gemini").join("antigravity-cli").join("conversations"),
        home.join(".gemini").join("antigravity-ide").join("conversations"),
        home.join(".claude").join("projects"),
        home.join(".codex").join("sessions"),
        home.join(".dsh").join("sessions"),
        home.join(".kimi").join("sessions"),
        home.join(".zcode").join("cli").join("db"),
    ];
    if let Some(codex_home) = std::env::var_os("CODEX_HOME") {
        roots.push(PathBuf::from(codex_home).join("sessions"));
    }

    let ld = live_dirty.clone();
    let od = overview_dirty.clone();
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        let Ok(ev) = res else { return };
        if matches!(ev.kind, EventKind::Access(_)) {
            return;
        }
        // 过滤 SQLite 读取触发的 -shm 文件噪音
        let relevant = ev.paths.iter().any(|p| {
            let s = p.to_string_lossy();
            !s.ends_with("-shm")
        });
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
}
