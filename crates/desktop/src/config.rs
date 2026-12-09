//! 桌面端配置持久化与地址校验。
//!
//! 配置文件位于 `%APPDATA%\flashhub\desktop.json`（Linux/macOS 回落 `$XDG_CONFIG_HOME` / `$HOME/.config`）。

use std::ffi::OsString;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

static CONFIG_IO_LOCK: Mutex<()> = Mutex::new(());
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const PLACEHOLDER_HOST: &str = "flashhub.example.com";

pub const DEFAULT_UPDATE_MODE: &str = "manual";
pub const DEFAULT_UPDATE_INTERVAL_HOURS: u32 = 24;
pub const MIN_UPDATE_INTERVAL_HOURS: u32 = 1;
pub const MAX_UPDATE_INTERVAL_HOURS: u32 = 720;

fn default_relay_listen() -> String {
    "127.0.0.1:6198".to_string()
}

fn default_relay_account() -> String {
    "small".to_string()
}

fn default_onebot_mode() -> String {
    "bidirectional".to_string()
}

fn default_onebot_transport() -> String {
    "reverse_ws".to_string()
}

fn default_true() -> bool {
    true
}

fn default_wx_mode() -> String {
    "native".to_string()
}

fn default_wx_backfill_hours() -> u32 {
    24
}

fn default_wx_bridge() -> String {
    "http://127.0.0.1:9000".to_string()
}

pub const MIN_WX_BACKFILL_HOURS: u32 = 0;
pub const MAX_WX_BACKFILL_HOURS: u32 = 168;

fn default_update_mode() -> String {
    DEFAULT_UPDATE_MODE.to_string()
}

fn default_update_interval_hours() -> u32 {
    DEFAULT_UPDATE_INTERVAL_HOURS
}

/// 桌面端系统通知配置（默认启用原生系统 Toast）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationUserConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for NotificationUserConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// 桌面端总配置，全字段带 `#[serde(default)]`，完全兼容旧版 `{"server": "..."}` 与单 `relay` 字段。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopConfig {
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub relay: RelayUserConfig,
    #[serde(default)]
    pub onebot_instances: Vec<OneBotInstanceConfig>,
    #[serde(default)]
    pub legacy_relay_migrated: bool,
    #[serde(default)]
    pub wechat: WechatUserConfig,
    #[serde(default)]
    pub update: UpdateUserConfig,
    #[serde(default)]
    pub notifications: NotificationUserConfig,
}

/// 内嵌单实例旧版配置（保留兼容旧版 `desktop.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayUserConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_relay_listen")]
    pub listen: String,
    #[serde(default = "default_relay_account")]
    pub account: String,
    #[serde(default)]
    pub collector_token: String,
    #[serde(default)]
    pub upstream: String,
}

impl Default for RelayUserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_start: false,
            listen: default_relay_listen(),
            account: default_relay_account(),
            collector_token: String::new(),
            upstream: String::new(),
        }
    }
}

/// 通用 OneBot v11 多实例配置（存盘）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneBotInstanceConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_onebot_mode")]
    pub mode: String,
    #[serde(default = "default_onebot_transport")]
    pub transport: String,
    #[serde(default = "default_relay_listen")]
    pub listen: String,
    #[serde(default)]
    pub forward_url: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub collector_token: String,
    #[serde(default)]
    pub upstream: String,
    #[serde(default = "default_true")]
    pub use_for_push: bool,
    #[serde(default = "default_true")]
    pub bot_enabled: bool,
}

/// 前端保存 OneBot 实例时的输入参数（空令牌默认保留原值，`clear_access_token` 可显式清空）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneBotInstanceInput {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_onebot_mode")]
    pub mode: String,
    #[serde(default = "default_onebot_transport")]
    pub transport: String,
    #[serde(default = "default_relay_listen")]
    pub listen: String,
    #[serde(default)]
    pub forward_url: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub clear_access_token: bool,
    #[serde(default)]
    pub collector_token: String,
    #[serde(default)]
    pub upstream: String,
    #[serde(default = "default_true")]
    pub use_for_push: bool,
    #[serde(default = "default_true")]
    pub bot_enabled: bool,
}

/// 暴露给前端的脱敏 OneBot 实例配置（绝不含明文令牌）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneBotInstancePublicConfig {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub auto_start: bool,
    pub mode: String,
    pub transport: String,
    pub listen: String,
    pub forward_url: String,
    pub has_access_token: bool,
    pub access_token_masked: String,
    pub has_collector_token: bool,
    pub collector_token_masked: String,
    pub upstream: String,
    pub use_for_push: bool,
    pub bot_enabled: bool,
}

/// 微信采集器配置（`native` 原生只读采集 / `wx-bridge` 兼容桥接；全字段带 default 兼容旧版 JSON）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WechatUserConfig {
    #[serde(default = "default_wx_mode")]
    pub mode: String, // "native" | "wx-bridge"
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default)]
    pub data_dir: String,
    #[serde(default)]
    pub account: String,
    #[serde(default = "default_wx_backfill_hours")]
    pub backfill_hours: u32,
    #[serde(default = "default_true")]
    pub include_groups: bool,
    #[serde(default)]
    pub include_private: bool,
    #[serde(default)]
    pub allowed_chats: Vec<String>,
    #[serde(default)]
    pub collector_token: String,
    #[serde(default = "default_wx_bridge")]
    pub bridge_url: String,
}

impl Default for WechatUserConfig {
    fn default() -> Self {
        Self {
            mode: default_wx_mode(),
            enabled: false,
            auto_start: false,
            data_dir: String::new(),
            account: String::new(),
            backfill_hours: default_wx_backfill_hours(),
            include_groups: true,
            include_private: false,
            allowed_chats: Vec::new(),
            collector_token: String::new(),
            bridge_url: default_wx_bridge(),
        }
    }
}

/// 暴露给前端的脱敏微信采集配置（绝不返回明文 `collector_token`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WechatPublicConfig {
    pub mode: String,
    pub enabled: bool,
    pub auto_start: bool,
    pub data_dir: String,
    pub account: String,
    pub backfill_hours: u32,
    pub include_groups: bool,
    pub include_private: bool,
    pub allowed_chats: Vec<String>,
    pub has_collector_token: bool,
    pub collector_token_masked: String,
    pub bridge_url: String,
}

/// 前端保存微信采集配置时的输入参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WechatConfigInput {
    #[serde(default = "default_wx_mode")]
    pub mode: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default)]
    pub data_dir: String,
    #[serde(default)]
    pub account: String,
    #[serde(default = "default_wx_backfill_hours")]
    pub backfill_hours: u32,
    #[serde(default = "default_true")]
    pub include_groups: bool,
    #[serde(default)]
    pub include_private: bool,
    #[serde(default)]
    pub allowed_chats: Vec<String>,
    #[serde(default)]
    pub collector_token: Option<String>,
    #[serde(default)]
    pub clear_collector_token: Option<bool>,
    #[serde(default = "default_wx_bridge")]
    pub bridge_url: String,
}

impl WechatUserConfig {
    pub fn normalized(&self) -> Self {
        let mode = match self.mode.trim().to_ascii_lowercase().as_str() {
            "wx-bridge" => "wx-bridge".to_string(),
            _ => "native".to_string(),
        };
        let backfill_hours = self
            .backfill_hours
            .clamp(MIN_WX_BACKFILL_HOURS, MAX_WX_BACKFILL_HOURS);
        let bridge_url = {
            let trimmed = self.bridge_url.trim();
            if trimmed.is_empty() {
                default_wx_bridge()
            } else {
                trimmed.to_string()
            }
        };
        Self {
            mode,
            enabled: self.enabled,
            auto_start: self.auto_start,
            data_dir: self.data_dir.trim().to_string(),
            account: self.account.trim().to_string(),
            backfill_hours,
            include_groups: self.include_groups,
            include_private: self.include_private,
            allowed_chats: self
                .allowed_chats
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            collector_token: self.collector_token.trim().to_string(),
            bridge_url,
        }
    }

    pub fn to_public(&self) -> WechatPublicConfig {
        let norm = self.normalized();
        let tok = norm.collector_token.trim();
        WechatPublicConfig {
            mode: norm.mode,
            enabled: norm.enabled,
            auto_start: norm.auto_start,
            data_dir: norm.data_dir,
            account: norm.account,
            backfill_hours: norm.backfill_hours,
            include_groups: norm.include_groups,
            include_private: norm.include_private,
            allowed_chats: norm.allowed_chats,
            has_collector_token: !tok.is_empty(),
            collector_token_masked: mask_secret(tok),
            bridge_url: norm.bridge_url,
        }
    }
}

/// 校验并合并微信配置输入（保留或清空 `collector_token`）。
pub fn validate_wechat_input(
    input: WechatConfigInput,
    existing: &WechatUserConfig,
) -> Result<WechatUserConfig, String> {
    let mode = input.mode.trim().to_ascii_lowercase();
    if !matches!(mode.as_str(), "native" | "wx-bridge") {
        return Err("微信采集模式仅允许 native 或 wx-bridge".to_string());
    }
    if !(MIN_WX_BACKFILL_HOURS..=MAX_WX_BACKFILL_HOURS).contains(&input.backfill_hours) {
        return Err(format!(
            "首次回溯小时数必须在 {MIN_WX_BACKFILL_HOURS} 到 {MAX_WX_BACKFILL_HOURS} 之间"
        ));
    }

    let bridge_raw = input.bridge_url.trim();
    let bridge_url = if bridge_raw.is_empty() {
        if mode == "wx-bridge" {
            return Err("wx-bridge 模式下 bridge_url 不能为空".to_string());
        }
        default_wx_bridge()
    } else {
        let parsed =
            tauri::Url::parse(bridge_raw).map_err(|e| format!("微信 bridge 地址无效: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.has_host()
            || parsed.host_str().is_none_or(str::is_empty)
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err("微信 bridge 地址格式无效（仅支持 http/https 且不可内嵌凭据）".to_string());
        }
        parsed.as_str().trim_end_matches('/').to_string()
    };

    let collector_token = if input.clear_collector_token == Some(true) {
        String::new()
    } else if let Some(tok) = input
        .collector_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tok.to_string()
    } else {
        existing.collector_token.trim().to_string()
    };

    let mut allowed_chats = Vec::new();
    for item in input.allowed_chats {
        let t = item.trim().to_string();
        if !t.is_empty() && !allowed_chats.contains(&t) {
            allowed_chats.push(t);
        }
    }

    let enabled = input.enabled.unwrap_or(existing.enabled) || input.auto_start;

    Ok(WechatUserConfig {
        mode,
        enabled,
        auto_start: input.auto_start,
        data_dir: input.data_dir.trim().to_string(),
        account: input.account.trim().to_string(),
        backfill_hours: input.backfill_hours,
        include_groups: input.include_groups,
        include_private: input.include_private,
        allowed_chats,
        collector_token,
        bridge_url,
    })
}

/// 桌面端更新策略配置（手动提示 / 周期自动更新）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateUserConfig {
    #[serde(default = "default_update_mode")]
    pub mode: String, // "manual" | "auto"
    #[serde(default = "default_update_interval_hours")]
    pub interval_hours: u32, // 1..=720, default 24
}

impl Default for UpdateUserConfig {
    fn default() -> Self {
        Self {
            mode: default_update_mode(),
            interval_hours: default_update_interval_hours(),
        }
    }
}

/// 校验并规范化桌面端更新策略配置。
pub fn validate_update_config(cfg: &UpdateUserConfig) -> Result<UpdateUserConfig, String> {
    let mode = cfg.mode.trim().to_ascii_lowercase();
    if !matches!(mode.as_str(), "manual" | "auto") {
        return Err("更新模式仅允许 manual（手动提示）或 auto（周期自动更新）".to_string());
    }
    if !(MIN_UPDATE_INTERVAL_HOURS..=MAX_UPDATE_INTERVAL_HOURS).contains(&cfg.interval_hours) {
        return Err(format!(
            "检查周期必须在 {MIN_UPDATE_INTERVAL_HOURS} 到 {MAX_UPDATE_INTERVAL_HOURS} 小时之间"
        ));
    }
    Ok(UpdateUserConfig {
        mode,
        interval_hours: cfg.interval_hours,
    })
}

/// 暴露给前端的脱敏 Relay 配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayPublicConfig {
    pub enabled: bool,
    pub auto_start: bool,
    pub listen: String,
    pub account: String,
    pub has_collector_token: bool,
    pub collector_token_masked: String,
    pub upstream: String,
}

/// 暴露给前端的桌面端公开配置（不含明文 `collector_token` / `access_token`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPublicConfig {
    pub server: Option<String>,
    pub configured: bool,
    /// 当前桌面壳是否自带无边框自绘顶栏。
    ///
    /// 恒为 `true`：前端只在探测到 `custom_titlebar === true` 时才渲染自定义顶栏，
    /// 避免旧版桌面端（无边框改造前）访问新版服务端时叠出「原生标题栏 + 自绘顶栏」双层。
    pub custom_titlebar: bool,
    pub relay: RelayPublicConfig,
    pub onebot_instances: Vec<OneBotInstancePublicConfig>,
    pub wechat: WechatPublicConfig,
    pub update: UpdateUserConfig,
    pub notifications: NotificationUserConfig,
}

pub fn is_valid_instance_id(id: &str) -> bool {
    let len = id.len();
    (1..=32).contains(&len)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn validate_ws_url(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed = tauri::Url::parse(trimmed).map_err(|e| format!("{label}格式无效: {e}"))?;
    if !matches!(parsed.scheme(), "ws" | "wss")
        || !parsed.has_host()
        || parsed.host_str().is_none_or(str::is_empty)
    {
        return Err(format!("{label}仅支持有效的 ws:// 或 wss:// 地址"));
    }
    Ok(trimmed.to_string())
}

/// 校验并归一化单条 OneBot 实例配置；当 `mode == "receive_only"` 时强制关闭推送与机器人。
pub fn validate_onebot_instance(
    item: &OneBotInstanceConfig,
    others: &[OneBotInstanceConfig],
) -> Result<OneBotInstanceConfig, String> {
    let id = item.id.trim().to_string();
    if !is_valid_instance_id(&id) {
        return Err("实例 ID 仅允许 1-32 位字母、数字、下划线或连字符".to_string());
    }

    let name = item.name.trim().to_string();
    let name_len = name.chars().count();
    if !(1..=40).contains(&name_len) {
        return Err("实例名称长度必须在 1 到 40 个字符之间".to_string());
    }

    let mode = item.mode.trim().to_ascii_lowercase();
    if !matches!(
        mode.as_str(),
        "receive_only" | "bidirectional" | "send_only"
    ) {
        return Err("工作模式仅允许 receive_only、bidirectional 或 send_only".to_string());
    }

    let transport = item.transport.trim().to_ascii_lowercase();
    if !matches!(transport.as_str(), "reverse_ws" | "forward_ws") {
        return Err("传输方式仅允许 reverse_ws 或 forward_ws".to_string());
    }

    let listen = item.listen.trim().to_string();
    if transport == "reverse_ws" {
        let addr: SocketAddr = listen
            .parse()
            .map_err(|e| format!("反向 WS 监听地址格式无效（示例 127.0.0.1:6198）: {e}"))?;
        if !addr.ip().is_loopback() {
            return Err("反向 WS 监听地址仅允许本机回环地址（如 127.0.0.1:6198）".to_string());
        }
        if item.enabled {
            for other in others {
                if other.id != id
                    && other.enabled
                    && other.transport.trim().eq_ignore_ascii_case("reverse_ws")
                    && let Ok(other_addr) = other.listen.trim().parse::<SocketAddr>()
                    && other_addr.port() == addr.port()
                {
                    return Err(format!(
                        "端口 {} 与已启用实例「{}」({}) 冲突",
                        addr.port(),
                        other.name,
                        other.id
                    ));
                }
            }
        }
    } else if !listen.is_empty() {
        let addr: SocketAddr = listen
            .parse()
            .map_err(|e| format!("监听地址格式无效: {e}"))?;
        if !addr.ip().is_loopback() {
            return Err("监听地址仅允许本机回环地址".to_string());
        }
    }

    let forward_url = item.forward_url.trim().to_string();
    if transport == "forward_ws" {
        if forward_url.is_empty() {
            return Err("正向 WS 模式必须填写协议端 forward_url（ws:// 或 wss://）".to_string());
        }
        validate_ws_url(&forward_url, "正向 WS 地址")?;
    } else if !forward_url.is_empty() {
        validate_ws_url(&forward_url, "正向 WS 地址")?;
    }

    let upstream = item.upstream.trim().to_string();
    if !upstream.is_empty() {
        validate_ws_url(&upstream, "上游 WS 地址")?;
    }

    let (use_for_push, bot_enabled) = if mode == "receive_only" {
        (false, false)
    } else {
        (item.use_for_push, item.bot_enabled)
    };

    Ok(OneBotInstanceConfig {
        id,
        name,
        enabled: item.enabled,
        auto_start: item.auto_start,
        mode,
        transport,
        listen,
        forward_url,
        access_token: item.access_token.trim().to_string(),
        collector_token: item.collector_token.trim().to_string(),
        upstream,
        use_for_push,
        bot_enabled,
    })
}

/// 将单实例列表与兼容字段 `relay` 同步，避免删光实例后下次启动再次从旧 `relay` 复活。
pub fn sync_legacy_relay_from_instances(cfg: &mut DesktopConfig) {
    if let Some(first) = cfg.onebot_instances.first() {
        cfg.relay = RelayUserConfig {
            enabled: first.enabled,
            auto_start: first.auto_start,
            listen: if first.listen.trim().is_empty() {
                default_relay_listen()
            } else {
                first.listen.clone()
            },
            account: first.id.clone(),
            collector_token: first.collector_token.clone(),
            upstream: first.upstream.clone(),
        };
    } else {
        cfg.relay = RelayUserConfig::default();
    }
}

impl OneBotInstanceConfig {
    /// 归一化单条实例（用于读取磁盘配置后的安全防线）。
    pub fn normalized(&self) -> Self {
        let mut copy = self.clone();
        copy.id = copy.id.trim().to_string();
        copy.name = copy.name.trim().to_string();
        copy.mode = copy.mode.trim().to_ascii_lowercase();
        copy.transport = copy.transport.trim().to_ascii_lowercase();
        copy.listen = copy.listen.trim().to_string();
        copy.forward_url = copy.forward_url.trim().to_string();
        copy.access_token = copy.access_token.trim().to_string();
        copy.collector_token = copy.collector_token.trim().to_string();
        copy.upstream = copy.upstream.trim().to_string();
        if copy.mode == "receive_only" {
            copy.use_for_push = false;
            copy.bot_enabled = false;
        }
        copy
    }

    pub fn to_public(&self) -> OneBotInstancePublicConfig {
        let norm = self.normalized();
        let access_tok = norm.access_token.trim();
        let collector_tok = norm.collector_token.trim();
        OneBotInstancePublicConfig {
            id: norm.id,
            name: norm.name,
            enabled: norm.enabled,
            auto_start: norm.auto_start,
            mode: norm.mode,
            transport: norm.transport,
            listen: norm.listen,
            forward_url: norm.forward_url,
            has_access_token: !access_tok.is_empty(),
            access_token_masked: mask_secret(access_tok),
            has_collector_token: !collector_tok.is_empty(),
            collector_token_masked: mask_secret(collector_tok),
            upstream: norm.upstream,
            use_for_push: norm.use_for_push,
            bot_enabled: norm.bot_enabled,
        }
    }
}

impl DesktopConfig {
    /// 将旧版单 `relay` 配置平滑迁移为 `onebot_instances`，并强制归一化 `receive_only` 实例。
    pub fn migrate_legacy_relay(&mut self) {
        if !self.onebot_instances.is_empty() {
            self.legacy_relay_migrated = true;
        } else if !self.legacy_relay_migrated && self.relay != RelayUserConfig::default() {
            let raw_acc = self.relay.account.trim();
            let id = if is_valid_instance_id(raw_acc) {
                raw_acc.to_string()
            } else {
                "small".to_string()
            };
            let mode = if raw_acc.eq_ignore_ascii_case("big") {
                "receive_only".to_string()
            } else {
                "bidirectional".to_string()
            };
            let name = if raw_acc.eq_ignore_ascii_case("big") {
                "QQ 大号（只收）".to_string()
            } else if raw_acc.eq_ignore_ascii_case("small") {
                "QQ 小号".to_string()
            } else {
                format!("OneBot ({id})")
            };
            let allow_send = mode != "receive_only";
            self.onebot_instances.push(OneBotInstanceConfig {
                id,
                name,
                enabled: self.relay.enabled,
                auto_start: self.relay.auto_start,
                mode,
                transport: default_onebot_transport(),
                listen: if self.relay.listen.trim().is_empty() {
                    default_relay_listen()
                } else {
                    self.relay.listen.trim().to_string()
                },
                forward_url: String::new(),
                access_token: String::new(),
                collector_token: self.relay.collector_token.trim().to_string(),
                upstream: self.relay.upstream.trim().to_string(),
                use_for_push: allow_send,
                bot_enabled: allow_send,
            });
            self.legacy_relay_migrated = true;
        }

        for inst in &mut self.onebot_instances {
            *inst = inst.normalized();
        }
    }

    /// 返回规范化后的更新策略配置，文件内存在非法字段时安全回落默认区间。
    pub fn effective_update_config(&self) -> UpdateUserConfig {
        validate_update_config(&self.update).unwrap_or_else(|_| {
            let mode = match self.update.mode.trim().to_ascii_lowercase().as_str() {
                "manual" => "manual".to_string(),
                "auto" => "auto".to_string(),
                _ => DEFAULT_UPDATE_MODE.to_string(),
            };
            let interval_hours = if (MIN_UPDATE_INTERVAL_HOURS..=MAX_UPDATE_INTERVAL_HOURS)
                .contains(&self.update.interval_hours)
            {
                self.update.interval_hours
            } else {
                DEFAULT_UPDATE_INTERVAL_HOURS
            };
            UpdateUserConfig {
                mode,
                interval_hours,
            }
        })
    }

    /// 判断是否已完成有效服务器配置（非空、合法 URL、且非示例占位域名）。
    pub fn is_server_configured(&self) -> bool {
        let Some(raw) = self.server.as_deref() else {
            return false;
        };
        let Ok(normalized) = normalize_server_url(raw) else {
            return false;
        };
        let Ok(parsed) = tauri::Url::parse(&normalized) else {
            return false;
        };
        parsed
            .host_str()
            .is_some_and(|h| !h.eq_ignore_ascii_case(PLACEHOLDER_HOST))
    }

    /// 返回规范化后的服务器地址（未配置或非法时返回 `None`）。
    pub fn effective_server(&self) -> Option<String> {
        if !self.is_server_configured() {
            return None;
        }
        self.server
            .as_deref()
            .and_then(|raw| normalize_server_url(raw).ok())
    }

    /// 转换为不含明文密钥的前端公开视图。
    pub fn to_public(&self) -> DesktopPublicConfig {
        let token = self.relay.collector_token.trim();
        DesktopPublicConfig {
            server: self.effective_server(),
            configured: self.is_server_configured(),
            custom_titlebar: true,
            relay: RelayPublicConfig {
                enabled: self.relay.enabled,
                auto_start: self.relay.auto_start,
                listen: self.relay.listen.clone(),
                account: self.relay.account.clone(),
                has_collector_token: !token.is_empty(),
                collector_token_masked: mask_secret(token),
                upstream: self.relay.upstream.clone(),
            },
            onebot_instances: self
                .onebot_instances
                .iter()
                .map(OneBotInstanceConfig::to_public)
                .collect(),
            wechat: self.wechat.to_public(),
            update: self.effective_update_config(),
            notifications: self.notifications.clone(),
        }
    }
}

fn mask_secret(s: &str) -> String {
    let n = s.chars().count();
    if n == 0 {
        return String::new();
    }
    if n <= 6 {
        return "*".repeat(n);
    }
    let head: String = s.chars().take(2).collect();
    let tail: String = s.chars().skip(n - 2).collect();
    format!("{head}{}{tail}", "*".repeat(n - 4))
}

/// 规范化服务器根地址：trim、缺协议自动补 `https://`、仅允许 `http`/`https`、
/// 校验有效 host、禁止内嵌用户名/密码、去除末尾斜杠。
pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("服务器地址不能为空".to_string());
    }

    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };

    let parsed = tauri::Url::parse(&candidate).map_err(|e| format!("服务器地址格式无效: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("仅支持 http 或 https 协议".to_string());
    }
    if !parsed.has_host() || parsed.host_str().is_none_or(str::is_empty) {
        return Err("服务器地址缺少有效主机名".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("服务器地址不允许内嵌用户名或密码".to_string());
    }

    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

fn non_empty_path(val: Option<OsString>) -> Option<PathBuf> {
    val.filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// 返回配置文件路径：`%APPDATA%\flashhub\desktop.json`（回落 `$XDG_CONFIG_HOME` / `$HOME/.config`）。
pub fn config_path() -> Option<PathBuf> {
    config_path_from(
        std::env::var_os("APPDATA"),
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

fn config_path_from(
    app_data: Option<OsString>,
    xdg_config_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = non_empty_path(app_data) {
        return Some(dir.join("flashhub").join("desktop.json"));
    }
    if let Some(dir) = non_empty_path(xdg_config_home) {
        return Some(dir.join("flashhub").join("desktop.json"));
    }
    non_empty_path(home).map(|h| h.join(".config").join("flashhub").join("desktop.json"))
}

pub(crate) fn temp_path_for(path: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".{}.{seq}.tmp", std::process::id()));
    PathBuf::from(os)
}

fn rename_with_retry(tmp_path: &Path, path: &Path) -> std::io::Result<()> {
    let mut retries_left = if cfg!(windows) { 5usize } else { 0usize };
    loop {
        match std::fs::rename(tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && retries_left > 0 => {
                retries_left -= 1;
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(e) => return Err(e),
        }
    }
}

/// 原子写入文件：创建父目录、写入临时文件并 `sync_all`、再原子 `rename` 替换。
pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建{label}目录失败: {e}"))?;
    }

    let tmp_path = temp_path_for(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("写入临时{label}失败: {e}"));
    }

    if let Err(e) = rename_with_retry(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("替换{label}文件失败: {e}"));
    }

    Ok(())
}

/// 读取指定路径的配置；文件不存在或解析失败时返回默认值，并自动平滑迁移旧版单 `relay` 配置。
pub fn load_config(path: &Path) -> DesktopConfig {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DesktopConfig::default();
    };
    let mut cfg = serde_json::from_str::<DesktopConfig>(&raw).unwrap_or_default();
    cfg.migrate_legacy_relay();
    cfg
}

/// 读取当前用户桌面端配置（受进程级配置锁保护）。
pub fn load_current_config() -> DesktopConfig {
    let _guard = CONFIG_IO_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    config_path().map(|p| load_config(&p)).unwrap_or_default()
}

/// 原子保存配置到指定路径（临时文件 + `sync_all` + `rename`）。
pub fn save_config(path: &Path, cfg: &DesktopConfig) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(cfg).map_err(|e| format!("序列化配置失败: {e}"))?;
    write_bytes_atomic(path, &bytes, "配置")
}

/// 在进程级配置锁保护下执行读-改-写原子更新，避免并发请求互相覆盖。
pub fn update_current_config<F, R>(f: F) -> Result<R, String>
where
    F: FnOnce(&mut DesktopConfig) -> Result<R, String>,
{
    let _guard = CONFIG_IO_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = config_path().ok_or_else(|| "无法定位桌面端配置目录".to_string())?;
    let mut cfg = load_config(&path);
    let out = f(&mut cfg)?;
    save_config(&path, &cfg)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "flashhub-config-test-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_instance(id: &str, listen: &str) -> OneBotInstanceConfig {
        OneBotInstanceConfig {
            id: id.into(),
            name: format!("实例 {id}"),
            enabled: true,
            auto_start: true,
            mode: "bidirectional".into(),
            transport: "reverse_ws".into(),
            listen: listen.into(),
            forward_url: String::new(),
            access_token: String::new(),
            collector_token: "col-secret-123".into(),
            upstream: String::new(),
            use_for_push: true,
            bot_enabled: true,
        }
    }

    #[test]
    fn normalize_server_url_adds_scheme_strips_slash_and_validates() {
        assert_eq!(
            normalize_server_url("  hub.example.org:8443/  ").unwrap(),
            "https://hub.example.org:8443"
        );
        assert_eq!(
            normalize_server_url("http://127.0.0.1:8080///").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            normalize_server_url("https://hub.example.org/sub/").unwrap(),
            "https://hub.example.org/sub"
        );

        assert!(normalize_server_url("").is_err());
        assert!(normalize_server_url("   ").is_err());
        assert!(normalize_server_url("ftp://hub.example.org").is_err());
        assert!(normalize_server_url("file:///etc/passwd").is_err());
        assert!(normalize_server_url("https://user:pass@hub.example.org").is_err());
        assert!(normalize_server_url("https://user@hub.example.org").is_err());
    }

    #[test]
    fn is_server_configured_rejects_empty_and_placeholder() {
        assert!(!DesktopConfig::default().is_server_configured());

        let empty = DesktopConfig {
            server: Some("   ".into()),
            ..Default::default()
        };
        assert!(!empty.is_server_configured());

        let placeholder = DesktopConfig {
            server: Some("https://flashhub.example.com:8443".into()),
            ..Default::default()
        };
        assert!(!placeholder.is_server_configured());

        let real = DesktopConfig {
            server: Some("https://hub.example.org:8443".into()),
            ..Default::default()
        };
        assert!(real.is_server_configured());
        assert_eq!(
            real.effective_server().as_deref(),
            Some("https://hub.example.org:8443")
        );
    }

    #[test]
    fn config_round_trip_and_legacy_relay_migration() {
        let dir = unique_test_dir("roundtrip");
        let path = dir.join("desktop.json");

        // 兼容旧版仅包含 server 的 JSON：relay 为默认值，不应凭空生成 onebot_instances
        std::fs::write(&path, r#"{"server":"https://hub.example.org:8443"}"#).unwrap();
        let legacy = load_config(&path);
        assert!(legacy.is_server_configured());
        assert!(legacy.onebot_instances.is_empty());
        assert_eq!(legacy.relay.listen, "127.0.0.1:6198");
        assert_eq!(legacy.relay.account, "small");
        assert_eq!(legacy.wechat.bridge_url, "http://127.0.0.1:9000");
        assert_eq!(legacy.update.mode, DEFAULT_UPDATE_MODE);
        assert_eq!(legacy.update.interval_hours, DEFAULT_UPDATE_INTERVAL_HOURS);
        assert!(legacy.notifications.enabled);

        // 旧版包含非默认 relay（big）：自动迁移为 receive_only 且关闭推送与机器人
        std::fs::write(
            &path,
            r#"{
              "server": "https://hub.example.org:8443",
              "relay": {
                "enabled": true,
                "auto_start": true,
                "listen": "127.0.0.1:6199",
                "account": "big",
                "collector_token": "tok-big-123456"
              }
            }"#,
        )
        .unwrap();
        let migrated_big = load_config(&path);
        assert_eq!(migrated_big.onebot_instances.len(), 1);
        let inst = &migrated_big.onebot_instances[0];
        assert_eq!(inst.id, "big");
        assert_eq!(inst.mode, "receive_only");
        assert_eq!(inst.transport, "reverse_ws");
        assert_eq!(inst.listen, "127.0.0.1:6199");
        assert!(!inst.use_for_push);
        assert!(!inst.bot_enabled);

        // 显式保存带 access_token 与 collector_token 的配置，公开视图必须全部脱敏
        let mut updated = legacy;
        let mut custom = sample_instance("bot-a", "127.0.0.1:6200");
        custom.access_token = "acc-secret-9999".into();
        updated.onebot_instances = vec![custom];
        updated.legacy_relay_migrated = true;
        updated.wechat.enabled = true;
        updated.update = UpdateUserConfig {
            mode: "auto".into(),
            interval_hours: 12,
        };

        save_config(&path, &updated).unwrap();
        let has_tmp = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!has_tmp);
        let reloaded = load_config(&path);
        assert_eq!(reloaded, updated);

        let public = reloaded.to_public();
        assert_eq!(public.onebot_instances.len(), 1);
        let pub_inst = &public.onebot_instances[0];
        assert!(pub_inst.has_access_token);
        assert!(!pub_inst.access_token_masked.contains("9999"));
        assert!(pub_inst.has_collector_token);
        assert!(!pub_inst.collector_token_masked.contains("123"));
        assert_eq!(public.update, updated.update);
        assert_eq!(mask_secret(""), "");
        assert_eq!(mask_secret("abcde"), "*****");
        assert_eq!(mask_secret("abcdef"), "******");
        assert_eq!(mask_secret("abcdefg"), "ab***fg");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_onebot_instance_checks_fields_conflicts_and_receive_only_normalization() {
        let existing = vec![sample_instance("inst-1", "127.0.0.1:6198")];

        // 端口冲突检测（仅针对已启用的 reverse_ws）
        let conflict = sample_instance("inst-2", "127.0.0.1:6198");
        assert!(validate_onebot_instance(&conflict, &existing).is_err());

        // 禁用态或 forward_ws 不与 6198 冲突
        let mut disabled = sample_instance("inst-2", "127.0.0.1:6198");
        disabled.enabled = false;
        assert!(validate_onebot_instance(&disabled, &existing).is_ok());

        let mut forward = sample_instance("inst-3", "127.0.0.1:6198");
        forward.transport = "forward_ws".into();
        forward.forward_url = "ws://127.0.0.1:3001".into();
        assert!(validate_onebot_instance(&forward, &existing).is_ok());

        // receive_only 强制归一化 use_for_push=false & bot_enabled=false
        let mut ro = sample_instance("inst-ro", "127.0.0.1:6201");
        ro.mode = "receive_only".into();
        ro.use_for_push = true;
        ro.bot_enabled = true;
        let norm = validate_onebot_instance(&ro, &existing).unwrap();
        assert!(!norm.use_for_push);
        assert!(!norm.bot_enabled);

        // 非法 ID / 名称 / 模式 / 传输 / 非回环地址 / 非法 forward_url
        let mut bad_id = sample_instance("bad id!", "127.0.0.1:6202");
        assert!(validate_onebot_instance(&bad_id, &[]).is_err());
        bad_id.id = "a".repeat(33);
        assert!(validate_onebot_instance(&bad_id, &[]).is_err());

        let mut bad_name = sample_instance("ok-1", "127.0.0.1:6202");
        bad_name.name = "   ".into();
        assert!(validate_onebot_instance(&bad_name, &[]).is_err());
        bad_name.name = "名".repeat(41);
        assert!(validate_onebot_instance(&bad_name, &[]).is_err());

        let mut bad_mode = sample_instance("ok-1", "127.0.0.1:6202");
        bad_mode.mode = "unknown".into();
        assert!(validate_onebot_instance(&bad_mode, &[]).is_err());

        let mut bad_ip = sample_instance("ok-1", "0.0.0.0:6202");
        assert!(validate_onebot_instance(&bad_ip, &[]).is_err());
        bad_ip.listen = "not-an-addr".into();
        assert!(validate_onebot_instance(&bad_ip, &[]).is_err());

        let mut bad_fw = sample_instance("ok-fw", "127.0.0.1:6203");
        bad_fw.transport = "forward_ws".into();
        bad_fw.forward_url = "http://127.0.0.1:3001".into();
        assert!(validate_onebot_instance(&bad_fw, &[]).is_err());
    }

    #[test]
    fn config_path_prefers_appdata_then_xdg_then_home() {
        assert_eq!(
            config_path_from(
                Some(OsString::from("/app")),
                Some(OsString::from("/xdg")),
                Some(OsString::from("/home")),
            ),
            Some(PathBuf::from("/app").join("flashhub").join("desktop.json"))
        );
        assert_eq!(
            config_path_from(
                None,
                Some(OsString::from("/xdg")),
                Some(OsString::from("/home")),
            ),
            Some(PathBuf::from("/xdg").join("flashhub").join("desktop.json"))
        );
    }

    #[test]
    fn validate_update_config_checks_mode_and_interval_bounds() {
        assert_eq!(
            validate_update_config(&UpdateUserConfig {
                mode: "manual".into(),
                interval_hours: 1,
            })
            .unwrap(),
            UpdateUserConfig {
                mode: "manual".into(),
                interval_hours: 1,
            }
        );
        assert_eq!(
            validate_update_config(&UpdateUserConfig {
                mode: " AUTO ".into(),
                interval_hours: 720,
            })
            .unwrap(),
            UpdateUserConfig {
                mode: "auto".into(),
                interval_hours: 720,
            }
        );

        assert!(
            validate_update_config(&UpdateUserConfig {
                mode: "disabled".into(),
                interval_hours: 24,
            })
            .is_err()
        );
        assert!(
            validate_update_config(&UpdateUserConfig {
                mode: "".into(),
                interval_hours: 24,
            })
            .is_err()
        );
        assert!(
            validate_update_config(&UpdateUserConfig {
                mode: "manual".into(),
                interval_hours: 0,
            })
            .is_err()
        );
        assert!(
            validate_update_config(&UpdateUserConfig {
                mode: "auto".into(),
                interval_hours: 721,
            })
            .is_err()
        );
    }

    /// 前端靠 `custom_titlebar` 判断是否渲染自绘顶栏，该标记必须在任何配置状态下都为 `true`。
    #[test]
    fn desktop_public_config_always_reports_custom_titlebar() {
        assert!(DesktopConfig::default().to_public().custom_titlebar);

        let configured = DesktopConfig {
            server: Some("https://hub.example.org:8443".into()),
            ..Default::default()
        };
        assert!(configured.to_public().custom_titlebar);

        // 磁盘上是脏配置（非法更新策略）时也照常为 true，不能随其他字段一起被降级
        let dirty = DesktopConfig {
            update: UpdateUserConfig {
                mode: "bogus".into(),
                interval_hours: 0,
            },
            ..Default::default()
        };
        assert!(dirty.to_public().custom_titlebar);
    }

    #[test]
    fn to_public_normalizes_invalid_update_config_from_disk() {
        let cfg = DesktopConfig {
            update: UpdateUserConfig {
                mode: "bogus".into(),
                interval_hours: 0,
            },
            ..Default::default()
        };
        assert_eq!(
            cfg.to_public().update,
            UpdateUserConfig {
                mode: "manual".into(),
                interval_hours: 24,
            }
        );
    }

    #[test]
    fn wechat_config_compat_validation_masking_and_decoupling() {
        // 兼容旧版仅包含 enabled + bridge_url 的配置
        let legacy: WechatUserConfig =
            serde_json::from_str(r#"{"enabled":true,"bridge_url":"http://127.0.0.1:9001"}"#)
                .unwrap();
        assert_eq!(legacy.mode, "native");
        assert!(legacy.enabled);
        assert_eq!(legacy.backfill_hours, 24);
        assert!(legacy.include_groups);
        assert!(!legacy.include_private);
        assert_eq!(legacy.bridge_url, "http://127.0.0.1:9001");

        // 公开视图必须严格脱敏 collector_token，且微信不再借用 OneBot 令牌
        let mut cfg = DesktopConfig::default();
        cfg.onebot_instances
            .push(sample_instance("qq1", "127.0.0.1:6198"));
        assert!(cfg.wechat.collector_token.is_empty());
        assert!(!cfg.to_public().wechat.has_collector_token);

        let saved = validate_wechat_input(
            WechatConfigInput {
                mode: "native".into(),
                enabled: Some(true),
                auto_start: true,
                data_dir: " ./wx_data ".into(),
                account: " wxid_1 ".into(),
                backfill_hours: 48,
                include_groups: true,
                include_private: true,
                allowed_chats: vec![" 123@chatroom ".into(), "".into(), "123@chatroom".into()],
                collector_token: Some("wx-secret-token-999".into()),
                clear_collector_token: None,
                bridge_url: String::new(),
            },
            &cfg.wechat,
        )
        .unwrap();
        assert!(saved.enabled);
        assert_eq!(saved.allowed_chats, vec!["123@chatroom".to_string()]);
        assert_eq!(saved.collector_token, "wx-secret-token-999");

        cfg.wechat = saved.clone();
        let pub_wx = cfg.to_public().wechat;
        assert!(pub_wx.has_collector_token);
        assert!(!pub_wx.collector_token_masked.contains("999"));

        // 省略 enabled（反序列化为 None）时保留既有 enabled=true；开启 auto_start 时自动置 enabled=true
        let omitted_input: WechatConfigInput = serde_json::from_str(
            r#"{"mode":"native","auto_start":false,"backfill_hours":12,"include_groups":true,"include_private":false}"#,
        )
        .unwrap();
        assert_eq!(omitted_input.enabled, None);
        let kept_enabled = validate_wechat_input(omitted_input, &saved).unwrap();
        assert!(kept_enabled.enabled);

        let auto_on_from_disabled = validate_wechat_input(
            WechatConfigInput {
                mode: "native".into(),
                enabled: None,
                auto_start: true,
                data_dir: String::new(),
                account: String::new(),
                backfill_hours: 24,
                include_groups: true,
                include_private: false,
                allowed_chats: vec![],
                collector_token: None,
                clear_collector_token: None,
                bridge_url: String::new(),
            },
            &WechatUserConfig::default(),
        )
        .unwrap();
        assert!(auto_on_from_disabled.enabled);

        // 空 collector_token 保留原值；clear_collector_token=true 清空
        let preserved = validate_wechat_input(
            WechatConfigInput {
                mode: "native".into(),
                enabled: Some(true),
                auto_start: false,
                data_dir: String::new(),
                account: String::new(),
                backfill_hours: 0,
                include_groups: true,
                include_private: false,
                allowed_chats: vec![],
                collector_token: Some("   ".into()),
                clear_collector_token: None,
                bridge_url: "http://127.0.0.1:9000".into(),
            },
            &saved,
        )
        .unwrap();
        assert_eq!(preserved.collector_token, "wx-secret-token-999");

        let cleared = validate_wechat_input(
            WechatConfigInput {
                mode: "wx-bridge".into(),
                enabled: Some(false),
                auto_start: false,
                data_dir: String::new(),
                account: String::new(),
                backfill_hours: 168,
                include_groups: true,
                include_private: false,
                allowed_chats: vec![],
                collector_token: None,
                clear_collector_token: Some(true),
                bridge_url: "http://127.0.0.1:9000/".into(),
            },
            &preserved,
        )
        .unwrap();
        assert!(!cleared.enabled);
        assert!(cleared.collector_token.is_empty());
        assert_eq!(cleared.bridge_url, "http://127.0.0.1:9000");

        // 越界 backfill_hours 与非法 mode 被拒绝
        assert!(
            validate_wechat_input(
                WechatConfigInput {
                    mode: "bogus".into(),
                    enabled: Some(false),
                    auto_start: false,
                    data_dir: String::new(),
                    account: String::new(),
                    backfill_hours: 24,
                    include_groups: true,
                    include_private: false,
                    allowed_chats: vec![],
                    collector_token: None,
                    clear_collector_token: None,
                    bridge_url: String::new(),
                },
                &cleared,
            )
            .is_err()
        );
        assert!(
            validate_wechat_input(
                WechatConfigInput {
                    mode: "native".into(),
                    enabled: Some(false),
                    auto_start: false,
                    data_dir: String::new(),
                    account: String::new(),
                    backfill_hours: 169,
                    include_groups: true,
                    include_private: false,
                    allowed_chats: vec![],
                    collector_token: None,
                    clear_collector_token: None,
                    bridge_url: String::new(),
                },
                &cleared,
            )
            .is_err()
        );
    }

    #[test]
    fn deleted_onebot_instance_does_not_resurrect_across_reloads_and_wechat_saves() {
        let dir = unique_test_dir("delete-no-resurrect");
        let path = dir.join("desktop.json");

        // 1. 模拟完整实机 JSON（包含非默认 relay + onebot_instances: [small] + wechat + update）
        let disk_json = r#"{
          "server": "https://hub.example.org:8443",
          "relay": {
            "enabled": true,
            "auto_start": true,
            "listen": "127.0.0.1:6198",
            "account": "small",
            "collector_token": "tok-small-123456",
            "upstream": ""
          },
          "onebot_instances": [
            {
              "id": "small",
              "name": "QQ 小号",
              "enabled": true,
              "auto_start": true,
              "mode": "bidirectional",
              "transport": "reverse_ws",
              "listen": "127.0.0.1:6198",
              "forward_url": "",
              "access_token": "",
              "collector_token": "tok-small-123456",
              "upstream": "",
              "use_for_push": true,
              "bot_enabled": true
            }
          ],
          "wechat": {
            "mode": "native",
            "enabled": false,
            "auto_start": false,
            "data_dir": "",
            "account": "",
            "backfill_hours": 24,
            "include_groups": true,
            "include_private": false,
            "allowed_chats": [],
            "collector_token": "",
            "bridge_url": "http://127.0.0.1:9000"
          },
          "update": {
            "mode": "manual",
            "interval_hours": 24
          }
        }"#;
        std::fs::write(&path, disk_json).unwrap();

        // 删除 small -> legacy_relay_migrated = true -> sync_legacy_relay_from_instances -> 保存 -> 重载
        let mut cfg = load_config(&path);
        assert_eq!(cfg.onebot_instances.len(), 1);
        assert!(cfg.legacy_relay_migrated);
        cfg.onebot_instances.retain(|x| x.id != "small");
        cfg.legacy_relay_migrated = true;
        sync_legacy_relay_from_instances(&mut cfg);
        save_config(&path, &cfg).unwrap();

        let reloaded = load_config(&path);
        assert!(reloaded.onebot_instances.is_empty());
        assert!(reloaded.legacy_relay_migrated);
        assert_eq!(reloaded.relay, RelayUserConfig::default());

        // 2. 紧接着模拟 save_wechat_config（load -> 修改 wechat -> save -> reload）
        let mut cfg_wx = load_config(&path);
        cfg_wx.wechat.enabled = true;
        cfg_wx.wechat.backfill_hours = 48;
        save_config(&path, &cfg_wx).unwrap();

        let reloaded_after_wx = load_config(&path);
        assert!(reloaded_after_wx.onebot_instances.is_empty());
        assert!(reloaded_after_wx.legacy_relay_migrated);
        assert!(reloaded_after_wx.wechat.enabled);
        assert_eq!(reloaded_after_wx.wechat.backfill_hours, 48);

        // 3. 即使磁盘同时包含 legacy_relay_migrated: true、onebot_instances: [] 与非默认 relay，也不得复活
        let dirty_disk_json = r#"{
          "server": "https://hub.example.org:8443",
          "legacy_relay_migrated": true,
          "relay": {
            "enabled": true,
            "auto_start": true,
            "listen": "127.0.0.1:6198",
            "account": "small",
            "collector_token": "tok-stale-999"
          },
          "onebot_instances": []
        }"#;
        std::fs::write(&path, dirty_disk_json).unwrap();
        let loaded_dirty = load_config(&path);
        assert!(loaded_dirty.legacy_relay_migrated);
        assert!(loaded_dirty.onebot_instances.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
