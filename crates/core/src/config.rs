use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub server: ServerConfig,
    pub onebot: OneBotConfig,
    #[serde(default)]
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

#[derive(Debug, Clone, Deserialize, Default)]
pub struct OwnerConfig {
    #[serde(default)]
    pub qq: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct IngestConfig {
    #[serde(default = "default_collector_token_file")]
    pub collector_token_file: PathBuf,
    #[serde(default = "default_max_batch")]
    pub max_batch: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FilterConfig {
    #[serde(default = "default_filter_mode")]
    pub mode: String,
    #[serde(default)]
    pub group_allow: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default = "default_min_length")]
    pub min_length: usize,
    #[serde(default = "default_min_image_bytes")]
    pub min_image_bytes: u64,
}

impl Default for FilterConfig {
    fn default() -> Self {
        Self {
            mode: default_filter_mode(),
            group_allow: Vec::new(),
            keywords: Vec::new(),
            min_length: default_min_length(),
            min_image_bytes: default_min_image_bytes(),
        }
    }
}

impl FilterConfig {
    /// 归一化过滤模式：忽略首尾空白与大小写匹配 `"strict"`，其余回退 `"smart"`。
    pub fn normalized_mode(&self) -> &'static str {
        if self.mode.trim().eq_ignore_ascii_case("strict") {
            "strict"
        } else {
            "smart"
        }
    }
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
        // owner.qq 允许留空：微信单源部署或打算在面板「QQ 机器人」页再填管理员 QQ 的用户，
        // 不应被强迫在配置文件里硬编码 QQ 号；是否配置由 /api/health 的 owner_configured 反映。
        if !matches!(
            self.onebot.small.role.as_str(),
            "interactive" | "bidirectional" | "send_only" | "receive_only"
        ) {
            anyhow::bail!(
                "onebot.small.role 必须为 interactive / bidirectional / send_only / receive_only"
            );
        }
        if !matches!(self.onebot.big.role.as_str(), "readonly" | "receive_only") {
            anyhow::bail!("onebot.big.role 必须为 readonly 或 receive_only");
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
fn default_filter_mode() -> String {
    "smart".into()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cfg(small_role: &str, big_role: &str) -> Config {
        Config {
            server: ServerConfig {
                bind: "127.0.0.1:8080".into(),
                token: "tok".into(),
                data_dir: PathBuf::from("data"),
                media_dir: PathBuf::from("media"),
            },
            onebot: OneBotConfig {
                ws_bind: "127.0.0.1:6199".into(),
                small: OneBotAccount {
                    ws_path: "/onebot/small".into(),
                    http: "http://127.0.0.1:5700".into(),
                    access_token: None,
                    send: None,
                    role: small_role.into(),
                },
                big: OneBotAccount {
                    ws_path: "/onebot/big".into(),
                    http: "http://127.0.0.1:5701".into(),
                    access_token: None,
                    send: None,
                    role: big_role.into(),
                },
            },
            owner: OwnerConfig { qq: "10001".into() },
            ingest: IngestConfig::default(),
            filter: FilterConfig::default(),
            llm: LlmConfig {
                base_url: String::new(),
                api_key_file: PathBuf::from("key"),
                text_model: String::new(),
                vision_model: None,
                timeout_ms: 1000,
            },
            vision: VisionConfig::default(),
            push: PushConfig::default(),
            qa: QaConfig::default(),
        }
    }

    /// 管理员 QQ 允许留空：微信单源部署或准备在面板里再填的用户不应被强制硬编码。
    #[test]
    fn validate_accepts_empty_and_omitted_owner_qq() {
        let mut cfg = sample_cfg("interactive", "readonly");
        cfg.owner.qq = String::new();
        assert!(cfg.validate().is_ok(), "空 owner.qq 应放行");
        cfg.owner.qq = "   ".into();
        assert!(cfg.validate().is_ok(), "纯空白 owner.qq 应放行");

        // 省略整个 [owner] 段也能加载（serde(default) 落到默认空值），并照常通过校验
        let raw = r#"
            [server]
            token = "tok"

            [onebot.small]
            ws_path = "/onebot/small"
            http = "http://127.0.0.1:5700"
            role = "interactive"

            [onebot.big]
            ws_path = "/onebot/big"
            http = "http://127.0.0.1:5701"
            role = "readonly"

            [llm]
            base_url = "http://127.0.0.1:1/v1"
            api_key_file = "key"
            text_model = "model"
        "#;
        let parsed: Config = toml::from_str(raw).expect("省略 [owner] 应能反序列化");
        assert_eq!(parsed.owner.qq, "");
        assert!(parsed.validate().is_ok(), "省略 [owner] 应通过校验");
    }

    #[test]
    fn validate_accepts_compatible_onebot_roles_and_rejects_invalid() {
        for small_role in ["interactive", "bidirectional", "send_only", "receive_only"] {
            for big_role in ["readonly", "receive_only"] {
                assert!(
                    sample_cfg(small_role, big_role).validate().is_ok(),
                    "应兼容 small={small_role}, big={big_role}"
                );
            }
        }
        assert!(sample_cfg("readonly", "readonly").validate().is_err());
        assert!(sample_cfg("interactive", "interactive").validate().is_err());
        assert!(sample_cfg("interactive", "send_only").validate().is_err());
    }
}
