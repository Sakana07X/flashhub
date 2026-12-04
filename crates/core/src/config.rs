use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub server: ServerConfig,
    pub onebot: OneBotConfig,
    pub owner: OwnerConfig,
    #[serde(default)]
    pub ingest: IngestConfig,
    #[serde(default)]
    pub filter: FilterConfig,
    pub llm: LlmConfig,
    #[serde(default)]
    pub vision: VisionConfig,
    #[serde(default)]
    pub push: PushConfig,
    #[serde(default)]
    pub qa: QaConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_bind")]
    pub bind: String,
    pub token: String,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default = "default_media_dir")]
    pub media_dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OneBotConfig {
    #[serde(default = "default_ws_bind")]
    pub ws_bind: String,
    pub small: OneBotAccount,
    pub big: OneBotAccount,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OneBotAccount {
    pub ws_path: String,
    pub http: String,
    #[serde(default)]
    pub access_token: Option<String>,
    /// 发送通道：ws（默认，走反向 WS action）或 http。
    #[serde(default)]
    pub send: Option<String>,
    #[serde(default = "default_role")]
    pub role: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OwnerConfig {
    pub qq: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct IngestConfig {
    #[serde(default = "default_collector_token_file")]
    pub collector_token_file: PathBuf,
    #[serde(default = "default_max_batch")]
    pub max_batch: usize,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct FilterConfig {
    #[serde(default)]
    pub group_allow: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default = "default_min_length")]
    pub min_length: usize,
    #[serde(default = "default_min_image_bytes")]
    pub min_image_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LlmConfig {
    pub base_url: String,
    pub api_key_file: PathBuf,
    pub text_model: String,
    #[serde(default)]
    pub vision_model: Option<String>,
    #[serde(default = "default_llm_timeout")]
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VisionConfig {
    #[serde(default = "default_vision_mode")]
    pub mode: String,
    #[serde(default = "default_max_edge")]
    pub max_edge_px: u32,
    #[serde(default = "default_jpeg_quality")]
    pub jpeg_quality: u8,
    #[serde(default = "default_max_image_bytes")]
    pub max_bytes: usize,
    #[serde(default)]
    pub groups_allow: Vec<String>,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self {
            mode: default_vision_mode(),
            max_edge_px: default_max_edge(),
            jpeg_quality: default_jpeg_quality(),
            max_bytes: default_max_image_bytes(),
            groups_allow: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PushConfig {
    #[serde(default = "default_merge_window")]
    pub merge_window_sec: u64,
    #[serde(default = "default_max_per_minute")]
    pub max_per_minute: u32,
    #[serde(default)]
    pub quiet_hours: Vec<String>,
    #[serde(default)]
    pub daily_digest_at: Option<String>,
    #[serde(default = "default_threshold")]
    pub important_threshold: f32,
    /// 静默时段使用的时区偏移（分钟），默认东八区 480。
    #[serde(default = "default_tz_offset")]
    pub tz_offset_minutes: i32,
}

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            merge_window_sec: default_merge_window(),
            max_per_minute: default_max_per_minute(),
            quiet_hours: Vec::new(),
            daily_digest_at: None,
            important_threshold: default_threshold(),
            tz_offset_minutes: default_tz_offset(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct QaConfig {
    #[serde(default = "default_context_rounds")]
    pub context_rounds: usize,
    #[serde(default = "default_max_tool_rounds")]
    pub max_tool_rounds: usize,
    #[serde(default = "default_tool_timeout")]
    pub tool_timeout_ms: u64,
}

impl Default for QaConfig {
    fn default() -> Self {
        Self {
            context_rounds: default_context_rounds(),
            max_tool_rounds: default_max_tool_rounds(),
            tool_timeout_ms: default_tool_timeout(),
        }
    }
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let raw = std::fs::read_to_string(path.as_ref())?;
        let cfg: Config = toml::from_str(&raw)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if self.server.token.trim().is_empty() {
            anyhow::bail!("server.token 不能为空");
        }
        if self.owner.qq.trim().is_empty() {
            anyhow::bail!("owner.qq 不能为空");
        }
        if self.onebot.small.role != "interactive" {
            anyhow::bail!("onebot.small.role 必须为 interactive");
        }
        if self.onebot.big.role != "readonly" {
            anyhow::bail!("onebot.big.role 必须为 readonly");
        }
        match self.vision.mode.as_str() {
            "off" | "fallback" | "always" => {}
            other => anyhow::bail!("vision.mode 非法: {other}"),
        }
        Ok(())
    }

    pub fn read_api_key(&self) -> anyhow::Result<String> {
        let s = std::fs::read_to_string(&self.llm.api_key_file)?;
        Ok(s.trim().to_string())
    }
}

fn default_bind() -> String {
    "127.0.0.1:8080".into()
}
fn default_ws_bind() -> String {
    "127.0.0.1:6199".into()
}
fn default_data_dir() -> PathBuf {
    PathBuf::from("/var/lib/flashhub/data")
}
fn default_media_dir() -> PathBuf {
    PathBuf::from("/var/lib/flashhub/media")
}
fn default_collector_token_file() -> PathBuf {
    PathBuf::from("/etc/flashhub/collector.token")
}
fn default_role() -> String {
    "readonly".into()
}
fn default_max_batch() -> usize {
    200
}
fn default_min_length() -> usize {
    8
}
fn default_min_image_bytes() -> u64 {
    20 * 1024
}
fn default_llm_timeout() -> u64 {
    60_000
}
fn default_vision_mode() -> String {
    "fallback".into()
}
fn default_max_edge() -> u32 {
    1024
}
fn default_jpeg_quality() -> u8 {
    80
}
fn default_max_image_bytes() -> usize {
    512_000
}
fn default_merge_window() -> u64 {
    30
}
fn default_max_per_minute() -> u32 {
    6
}
fn default_threshold() -> f32 {
    0.6
}

fn default_tz_offset() -> i32 {
    480
}
fn default_context_rounds() -> usize {
    10
}
fn default_max_tool_rounds() -> usize {
    3
}
fn default_tool_timeout() -> u64 {
    5_000
}
