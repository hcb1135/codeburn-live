use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const PILL_W: f32 = 48.0;
pub const PILL_H: f32 = 176.0;
pub const PANEL_W: f32 = 400.0;
pub const PANEL_H: f32 = 600.0;
pub const PILL_RADIUS: f32 = 24.0;
pub const PANEL_RADIUS: f32 = 14.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Period {
    Today,
    Week,
    Month,
    All,
}

impl Period {
    pub const ALL: [Period; 4] = [Period::Today, Period::Week, Period::Month, Period::All];

    pub fn cli_arg(self) -> &'static str {
        match self {
            Period::Today => "today",
            Period::Week => "week",
            Period::Month => "month",
            Period::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Period::Today => "今日",
            Period::Week => "近7天",
            Period::Month => "本月",
            Period::All => "全部",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMetric {
    Calls,
    Tokens,
    Cost,
}

impl SortMetric {
    pub const ALL: [SortMetric; 3] = [SortMetric::Calls, SortMetric::Tokens, SortMetric::Cost];

    pub fn label(self) -> &'static str {
        match self {
            SortMetric::Calls => "次数",
            SortMetric::Tokens => "Token",
            SortMetric::Cost => "花费",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenDropdown {
    None,
    Period,
    Cadence,
}

pub const CADENCE_CHOICES: &[(u64, &str)] = &[
    (500, "0.5秒 · 极速实时"),
    (1000, "1秒"),
    (2000, "2秒"),
    (5000, "5秒"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DemoSpeedCmd {
    Ramp,
    Constant { tps: f64, duration_ms: u64 },
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveSession {
    pub id: String,
    pub provider: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub context_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub last_activity_at: String,
    #[serde(default)]
    pub last_activity_ms: i64,
    #[serde(default)]
    pub idle_seconds: u64,
    #[serde(default)]
    pub subagent_count: Option<u32>,
    #[serde(default)]
    pub subagent_models: Option<Vec<String>>,
    #[serde(default)]
    pub tokens_per_second: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveSessionsBlock {
    pub window_seconds: u64,
    pub sessions: Vec<LiveSession>,
    #[serde(default)]
    pub total_tokens_per_second: Option<f64>,
    #[serde(default)]
    pub active_generating_count: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TopModel {
    pub name: String,
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub cost: f64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl TopModel {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }
}

#[derive(Debug, Clone, Default)]
pub struct OverviewSnapshot {
    #[allow(dead_code)]
    pub period: Option<Period>,
    pub cost: f64,
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub models: Vec<TopModel>,
    pub hydrating: bool,
    pub synced_at_hms: Option<String>,
    pub from_cache_only: bool,
}

impl OverviewSnapshot {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }
}

#[derive(Debug, Clone)]
pub struct PricingRefreshResult {
    pub ok: bool,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        url: String,
        sha256: String,
        size: u64,
        #[allow(dead_code)]
        notes: String,
    },
    Downloading {
        version: String,
        percent: u8,
    },
    Installing {
        version: String,
    },
    NotConfigured,
    Error(String),
}

pub fn format_provider_name(id: &str) -> String {
    match id {
        "claude" => "Claude Code".to_string(),
        "codex" => "Codex".to_string(),
        "cursor" => "Cursor".to_string(),
        "cursor-agent" => "Cursor Agent".to_string(),
        "dsh" => "DeepSeek Harness".to_string(),
        "antigravity" => "Antigravity".to_string(),
        "copilot" => "GitHub Copilot".to_string(),
        "gemini" => "Gemini CLI".to_string(),
        "kimi" => "Kimi CLI".to_string(),
        "kimicode" => "Kimi Code".to_string(),
        "opencode" => "OpenCode".to_string(),
        "cline" | "cline-cli" => "Cline".to_string(),
        "kilo-code" => "KiloCode".to_string(),
        "devin" => "Devin".to_string(),
        "goose" => "Goose".to_string(),
        "pi" => "Pi".to_string(),
        "droid" => "Droid".to_string(),
        "qwen" => "Qwen".to_string(),
        "warp" => "Warp".to_string(),
        "zcode" => "ZCode".to_string(),
        "zed" => "Zed".to_string(),
        other => other
            .split(['-', '_'])
            .filter(|s| !s.is_empty())
            .map(|w| {
                let mut ch = w.chars();
                match ch.next() {
                    Some(first) => format!("{}{}", first.to_uppercase(), ch.as_str()),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

pub fn format_cost(usd: f64) -> String {
    if !usd.is_finite() || usd <= 0.0 {
        return "$0.00".to_string();
    }
    if usd < 0.01 {
        format!("${usd:.4}")
    } else if usd < 100.0 {
        format!("${usd:.2}")
    } else {
        format!("${usd:.1}")
    }
}

pub fn format_tokens(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1}B", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub fn format_int_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub fn format_calls_compact(n: u64) -> String {
    if n >= 10_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        format_int_commas(n)
    }
}

pub const GENERATING_HOLD_SECONDS: f64 = 10.0;
pub const GENERATING_DECAY_END_SECONDS: f64 = 15.0;

/// 统一计算单个会话的空闲秒数、生成状态及平滑衰减后的有效速率（tok/s）。
/// 与后端 LIVE_GENERATING_WINDOW_SECONDS = 15 严格对齐，彻底消除 15s 断崖归零、卡片与顶栏打架及虚假 18 tok/s 问题。
pub fn eval_live_session_rate(sess: &LiveSession, now_ms: i64) -> (u64, bool, f64) {
    let idle_f = if sess.last_activity_ms > 0 {
        ((now_ms - sess.last_activity_ms).max(0) as f64) / 1000.0
    } else {
        sess.idle_seconds as f64
    };
    let idle_u = idle_f.round() as u64;
    if idle_f >= GENERATING_DECAY_END_SECONDS {
        return (idle_u, false, 0.0);
    }
    let decay = if idle_f <= GENERATING_HOLD_SECONDS {
        1.0
    } else {
        ((GENERATING_DECAY_END_SECONDS - idle_f)
            / (GENERATING_DECAY_END_SECONDS - GENERATING_HOLD_SECONDS))
            .clamp(0.0, 1.0)
    };
    let decayed_tps = sess
        .tokens_per_second
        .filter(|&v| v.is_finite() && v > 0.0)
        .map(|v| ((v * decay) * 10.0).round() / 10.0)
        .filter(|&v| v >= 0.5)
        .unwrap_or(0.0);
    let is_gen = idle_f <= GENERATING_HOLD_SECONDS || decayed_tps >= 0.5;
    (idle_u, is_gen, decayed_tps)
}

pub fn format_tps(tps: f64) -> String {
    if !tps.is_finite() || tps < 0.5 {
        return "0".to_string();
    }
    if tps >= 100.0 {
        format!("{}", tps.round() as u64)
    } else {
        format!("{tps:.1}")
    }
}

pub fn format_idle(seconds: u64) -> String {
    if seconds <= 2 {
        "刚刚".to_string()
    } else if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m", seconds / 60)
    }
}

pub fn now_hms() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

pub fn now_epoch_ms() -> i64 {
    Local::now().timestamp_millis()
}

pub fn parse_iso_ms(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_millis())
}
