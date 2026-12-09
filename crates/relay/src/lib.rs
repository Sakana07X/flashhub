//! 采集端通用 OneBot v11 中继（Q5）：支持反向 WS 与正向 WS、标准 `access_token` 鉴权、
//! 三模式严格边界（`receive_only` / `bidirectional` / `send_only`）、本地 SQLite `outbox` 断网补投与上游 WS 桥接。
//!
//! 兼容任意标准 OneBot v11 协议端（如 NapCat、LLOneBot、Lagrange 等），不绑定任何单一实现：
//! 1. `receive_only`（只收不发）：事件落本地 `outbox` → `POST /api/ingest`，绝不连上游发送 WS，拦截一切下行动作；
//! 2. `bidirectional`（可收可发）：事件落本地 `outbox` → `POST /api/ingest`，同时维护上游 WS（下行动作 + `echo` 回执 + 可选上行消息透传）；
//! 3. `send_only`（只发不收）：绝不入本地 `outbox` 或 `POST /api/ingest`，仅维护上游 WS 桥接与可选上行消息透传。
//!
//! 本模块不保存任何明文密钥到日志；日志会自动脱敏查询参数中的 `access_token`。

use std::collections::VecDeque;
use std::error::Error as StdError;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use flash_hub_core::ingest::normalize;
use flash_hub_core::onebot::event::Event;
use flash_hub_core::outbox;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue, Request as HttpRequest};

const MAX_LOG_ENTRIES: usize = 80;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// OneBot 中继工作模式，决定事件入库与上下行通道硬边界。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RelayMode {
    /// 只收不发：仅本地入队并转发 `/api/ingest`，绝不连接上游发送 WS，拦截一切下行发送帧。
    ReceiveOnly,
    /// 可收可发：事件落本地队列补投 `/api/ingest`，同时维护上游 WS 桥接与可选实时机器人透传。
    #[default]
    Bidirectional,
    /// 只发不收：绝不写本地 `outbox` 或 `/api/ingest`，仅维护上游 WS 桥接与可选实时机器人透传。
    SendOnly,
}

impl RelayMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReceiveOnly => "receive_only",
            Self::Bidirectional => "bidirectional",
            Self::SendOnly => "send_only",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "receive_only" | "readonly" => Some(Self::ReceiveOnly),
            "bidirectional" | "interactive" => Some(Self::Bidirectional),
            "send_only" => Some(Self::SendOnly),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for RelayMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "无效的 mode `{raw}`，仅允许 receive_only / bidirectional / send_only"
            ))
        })
    }
}

/// OneBot 本地协议端连接方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RelayTransport {
    /// 反向 WS：本进程监听本地端口，等待标准 OneBot v11 协议端连入。
    #[default]
    ReverseWs,
    /// 正向 WS：本进程主动连接协议端暴露的 WS 地址。
    ForwardWs,
}

impl RelayTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReverseWs => "reverse_ws",
            Self::ForwardWs => "forward_ws",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "reverse_ws" => Some(Self::ReverseWs),
            "forward_ws" => Some(Self::ForwardWs),
            _ => None,
        }
    }
}

/// 运行配置，来自 TOML 或桌面端组装。
#[derive(Clone)]
pub struct RelayConfig {
    /// 监听地址，默认只绑本机。
    pub listen: String,
    /// 本地队列文件；相对路径以配置文件所在目录为准。
    pub db: PathBuf,
    /// 服务端根地址，例如 https://flashhub.example.com:8443
    pub server: String,
    /// 采集令牌（服务端 x-collector-token）。
    pub token: Option<String>,
    /// 用户会话令牌（未配独立采集令牌时用于 Authorization: Bearer）。
    pub bearer_token: Option<String>,
    /// 实例 / 账号路径标识（例如 small / big 或自定义实例 ID）。
    pub account: String,
    /// 单批最多转发条数。
    pub batch: i64,
    /// 空闲轮询间隔（秒）。
    pub poll_secs: u64,
    /// 上游服务端的 OneBot 反向 WS 地址；未填时在可发送模式下自动按 `server` 推导。
    pub upstream: Option<String>,
    /// 可选采集器心跳名；非空且具备有效鉴权令牌时每 30 秒向服务端汇报心跳。
    pub heartbeat_name: Option<String>,
    /// 工作模式：`receive_only` / `bidirectional` / `send_only`。
    pub mode: RelayMode,
    /// 本地协议端接入方式：`reverse_ws` / `forward_ws`。
    pub transport: RelayTransport,
    /// 正向 WS 模式下协议端 WS 地址（`ws://` 或 `wss://`）。
    pub forward_url: Option<String>,
    /// 标准 OneBot v11 鉴权令牌。
    pub access_token: Option<String>,
    /// 是否允许作为服务端主动推送通道（`receive_only` 运行时强制 `false`）。
    pub use_for_push: bool,
    /// 是否将消息事件实时透传给服务端触发机器人响应（`receive_only` 运行时强制 `false`）。
    pub bot_enabled: bool,
}

fn redact_opt(opt: &Option<String>) -> Option<&'static str> {
    opt.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|_| "<redacted>")
}

fn redact_url_opt(opt: &Option<String>) -> Option<String> {
    opt.as_deref().map(sanitize_log_text)
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig")
            .field("listen", &self.listen)
            .field("db", &self.db)
            .field("server", &sanitize_log_text(&self.server))
            .field("token", &redact_opt(&self.token))
            .field("bearer_token", &redact_opt(&self.bearer_token))
            .field("account", &self.account)
            .field("batch", &self.batch)
            .field("poll_secs", &self.poll_secs)
            .field("upstream", &redact_url_opt(&self.upstream))
            .field("heartbeat_name", &self.heartbeat_name)
            .field("mode", &self.mode)
            .field("transport", &self.transport)
            .field("forward_url", &redact_url_opt(&self.forward_url))
            .field("access_token", &redact_opt(&self.access_token))
            .field("use_for_push", &self.use_for_push)
            .field("bot_enabled", &self.bot_enabled)
            .finish()
    }
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            db: PathBuf::from("relay.sqlite"),
            server: String::new(),
            token: None,
            bearer_token: None,
            account: default_account(),
            batch: default_batch(),
            poll_secs: default_poll(),
            upstream: None,
            heartbeat_name: None,
            mode: RelayMode::Bidirectional,
            transport: RelayTransport::ReverseWs,
            forward_url: None,
            access_token: None,
            use_for_push: true,
            bot_enabled: true,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawRelayConfig {
    #[serde(default)]
    listen: Option<String>,
    db: PathBuf,
    server: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    bearer_token: Option<String>,
    #[serde(default = "default_account")]
    account: String,
    #[serde(default = "default_batch")]
    batch: i64,
    #[serde(default = "default_poll")]
    poll_secs: u64,
    #[serde(default)]
    upstream: Option<String>,
    #[serde(default)]
    heartbeat_name: Option<String>,
    #[serde(default)]
    mode: Option<RelayMode>,
    #[serde(default)]
    transport: RelayTransport,
    #[serde(default)]
    forward_url: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    use_for_push: Option<bool>,
    #[serde(default)]
    bot_enabled: Option<bool>,
}

impl<'de> Deserialize<'de> for RelayConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawRelayConfig::deserialize(deserializer)?;
        let mode = raw.mode.unwrap_or_else(|| {
            if raw.account.trim().eq_ignore_ascii_case("big") {
                RelayMode::ReceiveOnly
            } else {
                RelayMode::Bidirectional
            }
        });
        let (use_for_push, bot_enabled) = if mode == RelayMode::ReceiveOnly {
            (false, false)
        } else {
            (
                raw.use_for_push.unwrap_or(true),
                raw.bot_enabled.unwrap_or(true),
            )
        };
        let listen = raw.listen.unwrap_or_else(|| match raw.transport {
            RelayTransport::ReverseWs => default_listen(),
            RelayTransport::ForwardWs => String::new(),
        });
        Ok(Self {
            listen,
            db: raw.db,
            server: raw.server,
            token: raw.token,
            bearer_token: raw.bearer_token,
            account: raw.account,
            batch: raw.batch,
            poll_secs: raw.poll_secs,
            upstream: raw.upstream,
            heartbeat_name: raw.heartbeat_name,
            mode,
            transport: raw.transport,
            forward_url: raw.forward_url,
            access_token: raw.access_token,
            use_for_push,
            bot_enabled,
        })
    }
}

fn default_listen() -> String {
    "127.0.0.1:6198".into()
}
fn default_account() -> String {
    "small".into()
}
fn default_batch() -> i64 {
    20
}
fn default_poll() -> u64 {
    2
}

fn clean_opt(opt: &Option<String>) -> Option<String> {
    opt.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn validate_ws_url(raw: &str, label: &str) -> anyhow::Result<()> {
    let parsed = reqwest::Url::parse(raw).map_err(|e| anyhow::anyhow!("{label}格式无效: {e}"))?;
    if !matches!(parsed.scheme(), "ws" | "wss") {
        anyhow::bail!("{label}仅支持 ws:// 或 wss:// 协议");
    }
    if !parsed.has_host() || parsed.host_str().is_none_or(str::is_empty) {
        anyhow::bail!("{label}缺少有效主机名");
    }
    Ok(())
}

impl RelayConfig {
    /// 读配置；`db` 相对路径解析为配置文件同目录。
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("读取配置 {} 失败: {e}", path.display()))?;
        let mut cfg: Self = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("解析配置 {} 失败: {e}", path.display()))?;
        if cfg.db.is_relative() {
            let base = path.parent().unwrap_or_else(|| Path::new("."));
            cfg.db = base.join(&cfg.db);
        }
        cfg.normalize();
        cfg.validate()?;
        Ok(cfg)
    }

    /// 归一化运行配置并强制落盘 `receive_only` 防线。
    pub fn normalize(&mut self) {
        self.listen = self.listen.trim().to_string();
        self.server = self.server.trim().to_string();
        self.account = self.account.trim().to_string();
        self.token = clean_opt(&self.token);
        self.bearer_token = clean_opt(&self.bearer_token);
        self.upstream = clean_opt(&self.upstream);
        self.heartbeat_name = clean_opt(&self.heartbeat_name);
        self.forward_url = clean_opt(&self.forward_url);
        self.access_token = clean_opt(&self.access_token);
        if self.mode == RelayMode::ReceiveOnly {
            self.use_for_push = false;
            self.bot_enabled = false;
        }
    }

    fn outbound_auth(&self) -> Option<OutboundAuth<'_>> {
        if let Some(tok) = self
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(OutboundAuth::CollectorToken(tok));
        }
        if let Some(tok) = self
            .bearer_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(OutboundAuth::BearerToken(tok));
        }
        None
    }

    /// 校验配置合法性。
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.server.trim().is_empty() {
            anyhow::bail!("server 不能为空");
        }
        if self.batch <= 0 {
            anyhow::bail!("batch 必须为正数");
        }
        if self.account.trim().is_empty() {
            anyhow::bail!("account 不能为空");
        }
        if self.transport == RelayTransport::ReverseWs && self.listen.trim().is_empty() {
            anyhow::bail!("reverse_ws 模式下 listen 不能为空");
        }
        if self.transport == RelayTransport::ForwardWs {
            let url = self
                .forward_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("forward_ws 模式下 forward_url 不能为空"))?;
            validate_ws_url(url, "forward_url ")?;
        }
        if let Some(up) = self
            .upstream
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_ws_url(up, "upstream ")?;
        }
        Ok(())
    }
}

/// 累计计数，供 /healthz 与运行状态展示。
#[derive(Debug, Default)]
pub struct RelayStats {
    pub forwarded: AtomicU64,
    pub failed: AtomicU64,
    pub dead: AtomicU64,
    pub blocked_sends: AtomicU64,
}

#[derive(Debug, Default)]
struct RuntimeTelemetry {
    last_heartbeat_at: AtomicI64,
    client_connected: AtomicBool,
    upstream_connected: AtomicBool,
    last_error: StdMutex<Option<String>>,
    logs: StdMutex<VecDeque<String>>,
}

impl RuntimeTelemetry {
    fn push_log(&self, line: impl AsRef<str>) {
        let clean = sanitize_log_text(line.as_ref());
        let mut guard = self
            .logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() >= MAX_LOG_ENTRIES {
            guard.pop_front();
        }
        guard.push_back(clean);
    }

    fn record_error(&self, err: impl AsRef<str>) {
        let clean = sanitize_log_text(err.as_ref());
        *self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(clean.clone());
        self.push_log(format!("[ERR] {clean}"));
    }

    fn clear_error(&self) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    fn set_heartbeat_at(&self, ts_ms: i64) {
        self.last_heartbeat_at.store(ts_ms, Ordering::Relaxed);
    }

    fn last_heartbeat_at(&self) -> Option<i64> {
        let ts = self.last_heartbeat_at.load(Ordering::Relaxed);
        (ts > 0).then_some(ts)
    }

    fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn recent_logs(&self) -> Vec<String> {
        self.logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutboundAuth<'a> {
    CollectorToken(&'a str),
    BearerToken(&'a str),
}

fn redact_needle(input: &str, needle: &str) -> String {
    let lower = input.to_ascii_lowercase();
    if !lower.contains(needle) {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(needle) {
        let start = cursor + rel;
        let val_start = start + needle.len();
        out.push_str(&input[cursor..val_start]);
        out.push_str("***");

        let rest = &input[val_start..];
        let val_len = rest
            .find(|c: char| {
                c == '&'
                    || c == '#'
                    || c.is_whitespace()
                    || matches!(c, '"' | '\'' | ')' | ',' | ';')
            })
            .unwrap_or(rest.len());
        cursor = val_start + val_len;
    }
    out.push_str(&input[cursor..]);
    out
}

/// 脱敏日志与 URL 中的 `access_token=`、`bearer_token=`、`collector_token=` 与 `Bearer ...`。
pub fn sanitize_log_text(input: &str) -> String {
    let mut out = input.to_string();
    for needle in [
        "access_token=",
        "bearer_token=",
        "collector_token=",
        "bearer ",
    ] {
        out = redact_needle(&out, needle);
    }
    out
}

/// 规范化 WS 请求地址（无路径时自动补 `/`），防止 tungstenite 发出 `GET ?query` 非法请求行。
pub fn normalize_ws_request_url(raw: &str) -> anyhow::Result<String> {
    let parsed =
        reqwest::Url::parse(raw.trim()).map_err(|e| anyhow::anyhow!("WS 地址格式无效: {e}"))?;
    if !matches!(parsed.scheme(), "ws" | "wss") {
        anyhow::bail!("WS 地址仅支持 ws:// 或 wss:// 协议");
    }
    if !parsed.has_host() || parsed.host_str().is_none_or(str::is_empty) {
        anyhow::bail!("WS 地址缺少有效主机名");
    }
    Ok(parsed.to_string())
}

fn collect_error_chain(err: &dyn StdError) -> Vec<String> {
    let mut parts = vec![err.to_string()];
    let mut source = err.source();
    while let Some(next) = source {
        let s = next.to_string();
        if parts.last().map(String::as_str) != Some(s.as_str()) {
            parts.push(s);
        }
        source = next.source();
    }
    parts
}

fn classify_http_error_chain(is_timeout: bool, is_connect: bool, parts: &[String]) -> String {
    let chain_raw = parts.join(" | ");
    let chain = chain_raw.to_ascii_lowercase();
    let raw = if is_timeout || chain.contains("timed out") || chain.contains("timeout") {
        "连接超时，请检查服务器地址或网络连通性".to_string()
    } else if chain.contains("handshake eof")
        || chain.contains("unexpected eof")
        || chain.contains("unexpected-eof")
        || chain.contains("close_notify")
        || chain.contains("connection reset")
        || chain.contains("10054")
        || chain.contains("broken pipe")
        || chain.contains("强迫关闭")
    {
        "TLS 握手被远端或中间网络重置，请检查域名/端口策略或代理设置".to_string()
    } else if chain.contains("certificate")
        || chain.contains("unknown issuer")
        || chain.contains("expired")
        || chain.contains("not valid")
        || chain.contains("invalid peer")
        || chain.contains("webpki")
        || chain.contains("x509")
    {
        "TLS 证书校验失败，请确认服务器 HTTPS 证书有效".to_string()
    } else if chain.contains("dns")
        || chain.contains("failed to lookup")
        || chain.contains("no such host")
        || chain.contains("could not resolve")
    {
        "域名解析失败，请检查服务器域名拼写".to_string()
    } else if chain.contains("refused") || chain.contains("10061") {
        "连接被拒绝，请确认 FlashHub 服务端已启动且端口正确".to_string()
    } else if is_connect {
        format!("无法连接到服务器，请检查地址、端口或代理设置: {chain_raw}")
    } else {
        format!("请求服务端失败: {chain_raw}")
    };
    sanitize_log_text(&raw)
}

/// 遍历完整 `std::error::Error::source()` 错误链，翻译常见 TLS/网络故障并脱敏输出。
pub fn format_http_error(err: &reqwest::Error) -> String {
    let parts = collect_error_chain(err);
    classify_http_error_chain(err.is_timeout(), err.is_connect(), &parts)
}

/// 当前毫秒时间戳；失败时退回 0（只会让退避提前，不影响正确性）。
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 把一条 OneBot 事件压成 `(去重键, ingest 请求体)`；非消息事件返回 None。
///
/// 去重键带上 self_id 与 scope，避免不同账号的同号 message_id 互相顶掉。
pub fn build_ingest(ev: &Event) -> Option<(String, Value)> {
    let Event::Message(me) = ev else {
        return None;
    };
    let msg = normalize(me)?;
    let scope = if me.is_group() { "group" } else { "private" };
    let external_id = if me.is_group() {
        me.group_id.map(|v| v.to_string())?
    } else {
        me.user_id.to_string()
    };
    let mid = {
        let s = msg.message_id.trim();
        if s.is_empty() {
            format!("{}:{}", msg.ts, msg.sender_id)
        } else {
            s.to_string()
        }
    };
    let key = format!("{}:{}:{}:{}", msg.self_id, scope, external_id, mid);
    let payload = json!({
        "platform": msg.platform,
        "scope": scope,
        "external_id": external_id,
        "name": msg.sender_name,
        "messages": [{
            "message_id": mid,
            "sender_id": msg.sender_id,
            "sender_name": msg.sender_name,
            "text": msg.text,
            "ts": msg.ts,
            "segments": msg.segments,
            "self_id": msg.self_id,
        }],
    });
    Some((key, payload))
}

/// 转发结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostOutcome {
    /// 服务端确认入库。
    Accepted,
    /// 服务端拒绝（ok=false / 非 2xx），可重试。
    Rejected,
}

/// POST 一条待发事件到服务端。
pub async fn post_one(
    client: &reqwest::Client,
    cfg: &RelayConfig,
    payload: &str,
) -> anyhow::Result<PostOutcome> {
    let url = format!("{}/api/ingest", cfg.server.trim_end_matches('/'));
    let mut req = client.post(&url).header("content-type", "application/json");
    match cfg.outbound_auth() {
        Some(OutboundAuth::CollectorToken(t)) => {
            req = req.header("x-collector-token", t);
        }
        Some(OutboundAuth::BearerToken(t)) => {
            req = req.header(axum::http::header::AUTHORIZATION, format!("Bearer {t}"));
        }
        None => {}
    }
    let resp = req
        .body(payload.to_string())
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("{}", format_http_error(&e)))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        anyhow::bail!("服务端返回 {status}: {body}");
    }
    if body.get("ok").and_then(Value::as_bool) == Some(false) {
        anyhow::bail!("服务端拒绝: {body}");
    }
    Ok(PostOutcome::Accepted)
}

/// 一轮转发：先淘汰过期/超量，再按序发送到期事件。
/// 遇到第一条失败就停，避免服务端不可达时把整队都推成死信。
pub async fn forward_once(
    pool: &SqlitePool,
    client: &reqwest::Client,
    cfg: &RelayConfig,
    stats: &RelayStats,
) -> anyhow::Result<usize> {
    forward_once_inner(pool, client, cfg, stats, None).await
}

async fn forward_once_inner(
    pool: &SqlitePool,
    client: &reqwest::Client,
    cfg: &RelayConfig,
    stats: &RelayStats,
    telemetry: Option<&RuntimeTelemetry>,
) -> anyhow::Result<usize> {
    if cfg.mode == RelayMode::SendOnly {
        return Ok(0);
    }
    let now = now_ms();
    outbox::evict(pool, now).await?;
    let rows = outbox::due(pool, now, cfg.batch).await?;
    let mut sent = 0;
    for row in rows {
        match post_one(client, cfg, &row.payload_json).await {
            Ok(PostOutcome::Accepted) => {
                outbox::mark_sent(pool, &[row.id]).await?;
                stats.forwarded.fetch_add(1, Ordering::Relaxed);
                sent += 1;
            }
            Ok(PostOutcome::Rejected) => {
                outbox::mark_failed(pool, row.id, now).await?;
                stats.failed.fetch_add(1, Ordering::Relaxed);
                if let Some(t) = telemetry {
                    t.record_error(format!("事件 id={} 被服务端拒绝，稍后重试", row.id));
                }
                break;
            }
            Err(e) => {
                let outcome = outbox::mark_failed(pool, row.id, now).await?;
                stats.failed.fetch_add(1, Ordering::Relaxed);
                let msg = if outcome == outbox::FailedOutcome::Dead {
                    stats.dead.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(id = row.id, "事件重试到上限，进死信: {e}");
                    format!("事件重试到上限，进死信 (id={}): {e}", row.id)
                } else {
                    tracing::warn!(id = row.id, "转发失败，稍后重试: {e}");
                    format!("转发失败，稍后重试 (id={}): {e}", row.id)
                };
                if let Some(t) = telemetry {
                    t.record_error(msg);
                }
                break;
            }
        }
    }
    if sent > 0
        && let Some(t) = telemetry
    {
        t.clear_error();
    }
    Ok(sent)
}

/// 常驻转发循环。
pub async fn run_forwarder(pool: SqlitePool, cfg: Arc<RelayConfig>, stats: Arc<RelayStats>) {
    let (_tx, rx) = watch::channel(false);
    run_forwarder_with_shutdown(pool, cfg, stats, None, rx).await;
}

async fn run_forwarder_with_shutdown(
    pool: SqlitePool,
    cfg: Arc<RelayConfig>,
    stats: Arc<RelayStats>,
    telemetry: Option<Arc<RuntimeTelemetry>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default();
    let interval = Duration::from_secs(cfg.poll_secs.max(1));
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        if let Err(e) = forward_once_inner(&pool, &client, &cfg, &stats, telemetry.as_deref()).await
        {
            tracing::warn!("转发轮次失败: {e}");
            if let Some(t) = telemetry.as_deref() {
                t.record_error(format!("转发轮次失败: {e}"));
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = shutdown_rx.changed() => break,
        }
    }
}

/// /healthz 输出。
#[derive(Debug, Clone, Serialize)]
pub struct Health {
    pub ok: bool,
    pub account: String,
    pub mode: String,
    pub transport: String,
    pub client_connected: bool,
    pub upstream_connected: bool,
    pub self_id: Option<String>,
    pub pending: i64,
    pub dead: i64,
    pub forwarded: u64,
    pub failed: u64,
    pub blocked_sends: u64,
}

/// 组装健康信息。
pub async fn health(pool: &SqlitePool, cfg: &RelayConfig, stats: &RelayStats) -> Health {
    let s = outbox::stats(pool).await.unwrap_or_default();
    Health {
        ok: s.dead == 0,
        account: cfg.account.clone(),
        mode: cfg.mode.as_str().to_string(),
        transport: cfg.transport.as_str().to_string(),
        client_connected: false,
        upstream_connected: false,
        self_id: None,
        pending: s.pending,
        dead: s.dead,
        forwarded: stats.forwarded.load(Ordering::Relaxed),
        failed: stats.failed.load(Ordering::Relaxed),
        blocked_sends: stats.blocked_sends.load(Ordering::Relaxed),
    }
}

#[derive(Clone)]
struct LocalSlot {
    conn_id: u64,
    tx: mpsc::Sender<String>,
}

#[derive(Clone)]
struct SessionCtx {
    cfg: Arc<RelayConfig>,
    pool: SqlitePool,
    stats: Arc<RelayStats>,
    telemetry: Arc<RuntimeTelemetry>,
    self_id: Arc<AtomicI64>,
    conn_seq: Arc<AtomicU64>,
    local: Arc<Mutex<Option<LocalSlot>>>,
    up_tx: mpsc::Sender<String>,
    shutdown_rx: watch::Receiver<bool>,
}

/// 可优雅停止的内嵌运行态句柄。
pub type RelayRuntime = RelayHandle;

/// 内嵌 relay 运行时句柄，提供健康状态、遥测指标、脱敏日志与优雅停止控制。
pub struct RelayHandle {
    cfg: Arc<RelayConfig>,
    pool: SqlitePool,
    stats: Arc<RelayStats>,
    telemetry: Arc<RuntimeTelemetry>,
    self_id: Arc<AtomicI64>,
    local: Arc<Mutex<Option<LocalSlot>>>,
    bound_addr: Option<SocketAddr>,
    local_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl RelayHandle {
    /// 实际绑定的本地监听地址（正向 WS 跳过绑定时为 `127.0.0.1:0` 占位）。
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// 实际绑定的本地监听地址；`forward_ws` 跳过本地绑定时返回 `None`。
    pub fn bound_addr(&self) -> Option<SocketAddr> {
        self.bound_addr
    }

    /// 本地协议端是否已连入（反向 WS 有活动连接或正向 WS 已连上协议端）。
    pub fn client_connected(&self) -> bool {
        self.telemetry.client_connected.load(Ordering::Relaxed)
    }

    /// 服务端上游 WS 是否已连接。
    pub fn upstream_connected(&self) -> bool {
        self.telemetry.upstream_connected.load(Ordering::Relaxed)
    }

    /// 最近从事件中识别到的机器人自身 `self_id`。
    pub fn self_id(&self) -> Option<String> {
        let id = self.self_id.load(Ordering::Relaxed);
        (id != 0).then(|| id.to_string())
    }

    /// `receive_only` 模式下累计拦截的下行发送动作计数。
    pub fn blocked_sends(&self) -> u64 {
        self.stats.blocked_sends.load(Ordering::Relaxed)
    }

    /// 当前运行模式。
    pub fn mode(&self) -> RelayMode {
        self.cfg.mode
    }

    /// 当前本地协议端传输方式。
    pub fn transport(&self) -> RelayTransport {
        self.cfg.transport
    }

    /// 读取当前队列与转发健康状态。
    pub async fn health(&self) -> Health {
        let mut h = health(&self.pool, &self.cfg, &self.stats).await;
        h.client_connected = self.client_connected();
        h.upstream_connected = self.upstream_connected();
        h.self_id = self.self_id();
        h
    }

    /// 最近一次向服务端上报心跳成功的 Unix 毫秒时间戳。
    pub fn last_heartbeat_at(&self) -> Option<i64> {
        self.telemetry.last_heartbeat_at()
    }

    /// 最近一次运行错误（已脱敏）。
    pub fn last_error(&self) -> Option<String> {
        self.telemetry.last_error()
    }

    /// 最近 80 条运行日志（已脱敏 `access_token`）。
    pub fn recent_logs(&self) -> Vec<String> {
        self.telemetry.recent_logs()
    }

    /// 向本地协议端投递下行动作帧；`receive_only` 模式下强制拦截、累计 `blocked_sends` 并记录审计日志。
    pub async fn try_send_downstream(&self, frame: &str) -> bool {
        dispatch_downstream(
            &self.local,
            self.cfg.mode,
            &self.stats,
            &self.telemetry,
            frame.to_string(),
        )
        .await
    }

    /// 发送优雅停止信号（支持共享引用），等待任务结束并释放监听端口与 SQLite 连接池。
    pub async fn stop_graceful(&self) {
        let _ = self.shutdown_tx.send(true);
        self.telemetry.push_log("正在停止 relay 服务...");
        let handles = {
            let mut guard = self.tasks.lock().await;
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            let _ = handle.await;
        }
        self.pool.close().await;
        self.telemetry.push_log("relay 已停止");
    }

    /// 发送优雅停止信号，等待任务结束并释放监听端口与 SQLite 连接池。
    pub async fn stop(self) {
        self.stop_graceful().await;
    }
}

fn derive_upstream_url(server: &str, account: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(server.trim()).ok()?;
    let ws_scheme = match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return None,
    };
    url.set_scheme(ws_scheme).ok()?;
    let base_path = url.path().trim_end_matches('/');
    let next_path = format!("{base_path}/onebot/{account}");
    url.set_path(&next_path);
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

fn resolve_upstream_url(cfg: &RelayConfig) -> Option<String> {
    if cfg.mode == RelayMode::ReceiveOnly {
        return None;
    }
    if let Some(u) = cfg
        .upstream
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(u.to_string());
    }
    derive_upstream_url(&cfg.server, &cfg.account)
}

/// 启动可嵌入的 relay 运行时；按 `transport` 绑定本地端口或拉起正向 WS，并启动队列转发、上游桥接与心跳任务。
pub async fn start_relay(mut cfg: RelayConfig) -> anyhow::Result<RelayHandle> {
    cfg.normalize();
    cfg.validate()?;

    let listener = match cfg.transport {
        RelayTransport::ReverseWs => Some(
            tokio::net::TcpListener::bind(&cfg.listen)
                .await
                .map_err(|e| anyhow::anyhow!("监听 {} 失败: {e}", cfg.listen))?,
        ),
        RelayTransport::ForwardWs => {
            if !cfg.listen.trim().is_empty() && !cfg.listen.eq_ignore_ascii_case("none") {
                Some(
                    tokio::net::TcpListener::bind(&cfg.listen)
                        .await
                        .map_err(|e| anyhow::anyhow!("监听 {} 失败: {e}", cfg.listen))?,
                )
            } else {
                None
            }
        }
    };
    let bound_addr = match &listener {
        Some(l) => Some(l.local_addr()?),
        None => None,
    };
    let local_addr = bound_addr.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));

    let pool = flash_hub_core::store::open(&cfg.db).await?;
    outbox::init(&pool).await?;

    let cfg = Arc::new(cfg);
    let stats = Arc::new(RelayStats::default());
    let telemetry = Arc::new(RuntimeTelemetry::default());
    let self_id = Arc::new(AtomicI64::new(0));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let (up_tx, up_rx) = mpsc::channel::<String>(256);
    let local: Arc<Mutex<Option<LocalSlot>>> = Arc::new(Mutex::new(None));
    let conn_seq = Arc::new(AtomicU64::new(0));

    let mut tasks = Vec::new();
    // 仅 ReceiveOnly / Bidirectional 会写入 outbox 与 POST /api/ingest；SendOnly 绝不触发入库转发。
    if cfg.mode != RelayMode::SendOnly {
        tasks.push(tokio::spawn(run_forwarder_with_shutdown(
            pool.clone(),
            cfg.clone(),
            stats.clone(),
            Some(telemetry.clone()),
            shutdown_rx.clone(),
        )));
    } else {
        drop(up_tx.clone());
    }

    let resolved_upstream = resolve_upstream_url(&cfg);
    if let Some(url) = resolved_upstream.as_ref() {
        tasks.push(tokio::spawn(bridge(BridgeContext {
            url: url.clone(),
            cfg: cfg.clone(),
            stats: stats.clone(),
            local: local.clone(),
            up_rx,
            telemetry: telemetry.clone(),
            shutdown_rx: shutdown_rx.clone(),
        })));
    } else {
        drop(up_rx);
    }

    if let (Some(name), Some(_)) = (
        cfg.heartbeat_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        cfg.outbound_auth(),
    ) {
        tasks.push(tokio::spawn(run_heartbeat(HeartbeatContext {
            pool: pool.clone(),
            cfg: cfg.clone(),
            stats: stats.clone(),
            self_id: self_id.clone(),
            bound_addr,
            name: name.to_string(),
            telemetry: telemetry.clone(),
            shutdown_rx: shutdown_rx.clone(),
        })));
    }

    let ctx = SessionCtx {
        cfg: cfg.clone(),
        pool: pool.clone(),
        stats: stats.clone(),
        telemetry: telemetry.clone(),
        self_id: self_id.clone(),
        conn_seq,
        local: local.clone(),
        up_tx,
        shutdown_rx: shutdown_rx.clone(),
    };

    if let Some(listener) = listener {
        let app = match cfg.transport {
            RelayTransport::ReverseWs => Router::new()
                .route("/onebot/{account}", get(onebot_ws_with_account))
                .route("/", get(onebot_ws_root))
                .route("/healthz", get(healthz))
                .with_state(ctx.clone()),
            RelayTransport::ForwardWs => Router::new()
                .route("/healthz", get(healthz))
                .with_state(ctx.clone()),
        };

        let mut server_shutdown = shutdown_rx.clone();
        let server_telemetry = telemetry.clone();
        tasks.push(tokio::spawn(async move {
            let res = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = server_shutdown.changed().await;
                })
                .await;
            if let Err(e) = res {
                tracing::warn!("relay HTTP 服务异常退出: {e}");
                server_telemetry.record_error(format!("HTTP 服务异常退出: {e}"));
            }
        }));
    }

    if cfg.transport == RelayTransport::ForwardWs {
        tasks.push(tokio::spawn(run_forward_ws_client(ctx)));
    }

    let upstream_display = resolved_upstream
        .as_deref()
        .map(sanitize_log_text)
        .unwrap_or_else(|| "none".into());
    let forward_display = cfg
        .forward_url
        .as_deref()
        .map(sanitize_log_text)
        .unwrap_or_else(|| "none".into());
    let listen_display = bound_addr
        .map(|a| a.to_string())
        .unwrap_or_else(|| "none".into());
    tracing::info!(
        listen = %listen_display,
        server = %cfg.server,
        db = %cfg.db.display(),
        account = %cfg.account,
        mode = %cfg.mode.as_str(),
        transport = %cfg.transport.as_str(),
        forward_url = %forward_display,
        upstream = %upstream_display,
        "relay 已启动"
    );
    telemetry.push_log(format!(
        "relay 已启动: listen={listen_display} account={} mode={} transport={} server={} upstream={upstream_display}",
        cfg.account,
        cfg.mode.as_str(),
        cfg.transport.as_str(),
        cfg.server
    ));

    Ok(RelayHandle {
        cfg,
        pool,
        stats,
        telemetry,
        self_id,
        local,
        bound_addr,
        local_addr,
        shutdown_tx,
        tasks: Mutex::new(tasks),
    })
}

struct HeartbeatContext {
    pool: SqlitePool,
    cfg: Arc<RelayConfig>,
    stats: Arc<RelayStats>,
    self_id: Arc<AtomicI64>,
    bound_addr: Option<SocketAddr>,
    name: String,
    telemetry: Arc<RuntimeTelemetry>,
    shutdown_rx: watch::Receiver<bool>,
}

async fn run_heartbeat(ctx: HeartbeatContext) {
    let HeartbeatContext {
        pool,
        cfg,
        stats,
        self_id,
        bound_addr,
        name,
        telemetry,
        mut shutdown_rx,
    } = ctx;
    let client = reqwest::Client::builder()
        .timeout(HEARTBEAT_TIMEOUT)
        .build()
        .unwrap_or_default();
    let url = format!(
        "{}/api/collector/heartbeat",
        cfg.server.trim_end_matches('/')
    );
    let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown_rx.changed() => break,
        }
        if *shutdown_rx.borrow() {
            break;
        }

        let h = health(&pool, &cfg, &stats).await;
        let sid = {
            let v = self_id.load(Ordering::Relaxed);
            (v != 0).then(|| v.to_string())
        };
        let status = if h.dead > 0 { "degraded" } else { "online" };
        let body = json!({
            "name": name,
            "platform": "qq",
            "version": flash_hub_core::VERSION,
            "status": status,
            "meta": {
                "pending": h.pending,
                "dead": h.dead,
                "forwarded": h.forwarded,
                "failed": h.failed,
                "blocked_sends": h.blocked_sends,
                "listen": bound_addr.map(|a| a.to_string()).unwrap_or_default(),
                "account": cfg.account,
                "mode": cfg.mode.as_str(),
                "transport": cfg.transport.as_str(),
                "client_connected": telemetry.client_connected.load(Ordering::Relaxed),
                "upstream_connected": telemetry.upstream_connected.load(Ordering::Relaxed),
                "self_id": sid,
                "use_for_push": cfg.use_for_push,
                "bot_enabled": cfg.bot_enabled,
            }
        });

        let mut req = client.post(&url).json(&body);
        match cfg.outbound_auth() {
            Some(OutboundAuth::CollectorToken(tok)) => {
                req = req.header("x-collector-token", tok);
            }
            Some(OutboundAuth::BearerToken(tok)) => {
                req = req.header(axum::http::header::AUTHORIZATION, format!("Bearer {tok}"));
            }
            None => {}
        }

        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                telemetry.set_heartbeat_at(now_ms());
                telemetry.clear_error();
            }
            Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                tracing::debug!("服务端尚未启用 /api/collector/heartbeat 接口 (HTTP 404)");
                telemetry.push_log("心跳接口未启用 (HTTP 404)，已跳过本次上报");
            }
            Ok(resp) => {
                let code = resp.status();
                tracing::warn!(%code, "采集器心跳返回非成功状态");
                telemetry.record_error(format!("心跳上报失败: HTTP {code}"));
            }
            Err(e) => {
                let detail = format_http_error(&e);
                tracing::warn!("采集器心跳发送失败: {detail}");
                telemetry.record_error(format!("心跳上报失败: {detail}"));
            }
        }
    }
}

async fn healthz(State(st): State<SessionCtx>) -> Json<Health> {
    let mut h = health(&st.pool, &st.cfg, &st.stats).await;
    h.client_connected = st.telemetry.client_connected.load(Ordering::Relaxed);
    h.upstream_connected = st.telemetry.upstream_connected.load(Ordering::Relaxed);
    let sid = st.self_id.load(Ordering::Relaxed);
    h.self_id = (sid != 0).then(|| sid.to_string());
    Json(h)
}

fn check_ws_access_token(expected: Option<&str>, headers: &HeaderMap, uri: &Uri) -> bool {
    let Some(expected) = expected.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };

    if let Some(auth_val) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = auth_val.trim();
        if trimmed.len() >= 7
            && trimmed[..7].eq_ignore_ascii_case("bearer ")
            && trimmed[7..].trim() == expected
        {
            return true;
        }
    }

    if let Some(query) = uri.query()
        && let Ok(parsed) = reqwest::Url::parse(&format!("http://localhost/?{query}"))
        && parsed
            .query_pairs()
            .any(|(k, v)| k == "access_token" && v == expected)
    {
        return true;
    }

    false
}

async fn onebot_ws_with_account(
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    AxumPath(account): AxumPath<String>,
    headers: HeaderMap,
    uri: Uri,
    State(st): State<SessionCtx>,
) -> impl IntoResponse {
    if account != st.cfg.account {
        tracing::warn!(%account, want = %st.cfg.account, "账号路径不匹配，拒绝接入");
        st.telemetry.push_log(format!(
            "拒绝未匹配账号接入: account={account} want={}",
            st.cfg.account
        ));
        return StatusCode::NOT_FOUND.into_response();
    }
    if !check_ws_access_token(st.cfg.access_token.as_deref(), &headers, &uri) {
        tracing::warn!(account = %st.cfg.account, "OneBot WS access_token 校验失败");
        st.telemetry
            .push_log("拒绝未授权的 OneBot WS 连接 (HTTP 401)");
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match ws {
        Ok(ws) => ws
            .on_upgrade(move |socket| handle_reverse_socket(socket, st))
            .into_response(),
        Err(rej) => rej.into_response(),
    }
}

async fn onebot_ws_root(
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    headers: HeaderMap,
    uri: Uri,
    State(st): State<SessionCtx>,
) -> impl IntoResponse {
    if !check_ws_access_token(st.cfg.access_token.as_deref(), &headers, &uri) {
        tracing::warn!(account = %st.cfg.account, "OneBot WS access_token 校验失败");
        st.telemetry
            .push_log("拒绝未授权的 OneBot WS 连接 (HTTP 401)");
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match ws {
        Ok(ws) => ws
            .on_upgrade(move |socket| handle_reverse_socket(socket, st))
            .into_response(),
        Err(rej) => rej.into_response(),
    }
}

async fn register_local_connection(st: &SessionCtx) -> (u64, mpsc::Receiver<String>) {
    let conn_id = st.conn_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let (down_tx, down_rx) = mpsc::channel::<String>(256);
    *st.local.lock().await = Some(LocalSlot {
        conn_id,
        tx: down_tx,
    });
    st.telemetry.client_connected.store(true, Ordering::Relaxed);
    (conn_id, down_rx)
}

async fn unregister_local_connection(st: &SessionCtx, conn_id: u64) {
    let mut guard = st.local.lock().await;
    if guard.as_ref().is_some_and(|slot| slot.conn_id == conn_id) {
        *guard = None;
        st.telemetry
            .client_connected
            .store(false, Ordering::Relaxed);
    }
}

enum FrameDisposition {
    None,
    ReplyLocal(String),
}

async fn process_incoming_text(
    text: String,
    st: &SessionCtx,
    accepted: &mut u64,
) -> FrameDisposition {
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return FrameDisposition::None;
    };

    // 协议端发起的 action 请求：本地直接应答，避免客户端等超时。
    if let Some(action) = v.get("action").and_then(Value::as_str) {
        let echo = v.get("echo").cloned().unwrap_or(Value::Null);
        let sid = st.self_id.load(Ordering::Relaxed);
        let reply = if action == "get_login_info" {
            json!({"status": "ok", "retcode": 0, "data": {"user_id": sid, "nickname": "relay"}, "echo": echo})
        } else {
            json!({"status": "ok", "retcode": 0, "data": {}, "echo": echo})
        };
        return FrameDisposition::ReplyLocal(reply.to_string());
    }

    // 带 echo 的响应帧：仅非 receive_only 模式回传上游动作回执。
    if v.get("echo").is_some() {
        if st.cfg.mode != RelayMode::ReceiveOnly {
            let _ = st.up_tx.try_send(text);
        }
        return FrameDisposition::None;
    }

    match serde_json::from_str::<Event>(&text) {
        Ok(ev) => {
            let raw_self_id = v.get("self_id").and_then(Value::as_i64).unwrap_or(0);
            match &ev {
                Event::Message(me) if me.self_id != 0 => {
                    st.self_id.store(me.self_id, Ordering::Relaxed);
                }
                Event::MetaEvent(m) if m.self_id != 0 => {
                    st.self_id.store(m.self_id, Ordering::Relaxed);
                }
                _ if raw_self_id != 0 => {
                    st.self_id.store(raw_self_id, Ordering::Relaxed);
                }
                _ => {}
            }

            if matches!(ev, Event::Message(_)) {
                // 硬防线：send_only 绝不写入本地 outbox，绝不触发 /api/ingest。
                if st.cfg.mode != RelayMode::SendOnly
                    && let Some((key, payload)) = build_ingest(&ev)
                {
                    match outbox::enqueue(&st.pool, &key, &payload.to_string(), now_ms()).await {
                        Ok(true) => {
                            *accepted += 1;
                            tracing::debug!(%key, "事件已入队");
                        }
                        Ok(false) => {}
                        Err(e) => {
                            tracing::warn!(%key, "入队失败: {e}");
                            st.telemetry.record_error(format!("入队失败 ({key}): {e}"));
                        }
                    }
                }

                // 可发送实例且开启机器人响应时，将消息事件实时透传至服务端触发机器人回复。
                if st.cfg.mode != RelayMode::ReceiveOnly && st.cfg.bot_enabled {
                    let _ = st.up_tx.try_send(text);
                }
            }
        }
        Err(e) => tracing::debug!("忽略无法解析的帧: {e}"),
    }

    FrameDisposition::None
}

async fn dispatch_downstream(
    local: &Arc<Mutex<Option<LocalSlot>>>,
    mode: RelayMode,
    stats: &RelayStats,
    telemetry: &RuntimeTelemetry,
    frame: String,
) -> bool {
    if mode == RelayMode::ReceiveOnly {
        stats.blocked_sends.fetch_add(1, Ordering::Relaxed);
        tracing::warn!("receive_only 模式拦截下行发送帧");
        telemetry.push_log("[AUDIT] receive_only 模式拦截一条下行发送动作帧");
        return false;
    }
    let tx = local.lock().await.as_ref().map(|slot| slot.tx.clone());
    if let Some(tx) = tx {
        return tx.send(frame).await.is_ok();
    }
    false
}

async fn handle_reverse_socket(mut socket: WebSocket, mut st: SessionCtx) {
    tracing::info!(account = %st.cfg.account, mode = %st.cfg.mode.as_str(), "协议端已连接（反向 WS）");
    st.telemetry.push_log(format!(
        "协议端已连接 (transport=reverse_ws account={} mode={})",
        st.cfg.account,
        st.cfg.mode.as_str()
    ));
    let (conn_id, mut down_rx) = register_local_connection(&st).await;
    let mut accepted = 0u64;

    loop {
        if *st.shutdown_rx.borrow() {
            let _ = socket.close().await;
            break;
        }
        tokio::select! {
            _ = st.shutdown_rx.changed() => {
                let _ = socket.close().await;
                break;
            }
            incoming = socket.recv() => {
                let Some(incoming) = incoming else { break };
                let text = match incoming {
                    Ok(Message::Text(t)) => t.as_str().to_string(),
                    Ok(Message::Binary(b)) => match std::str::from_utf8(&b) {
                        Ok(s) => s.to_string(),
                        Err(_) => continue,
                    },
                    Ok(Message::Close(_)) | Err(_) => break,
                    _ => continue,
                };
                if let FrameDisposition::ReplyLocal(reply) = process_incoming_text(text, &st, &mut accepted).await
                    && socket.send(Message::Text(reply.into())).await.is_err()
                {
                    break;
                }
            }
            Some(frame) = down_rx.recv() => {
                if st.cfg.mode == RelayMode::ReceiveOnly {
                    st.stats.blocked_sends.fetch_add(1, Ordering::Relaxed);
                    st.telemetry.push_log("[AUDIT] receive_only 模式拦截下行发送动作帧");
                    continue;
                }
                if socket.send(Message::Text(frame.into())).await.is_err() {
                    break;
                }
            }
        }
    }

    unregister_local_connection(&st, conn_id).await;
    tracing::info!(accepted, "协议端断开（反向 WS）");
    st.telemetry.push_log(format!(
        "协议端断开 (transport=reverse_ws accepted={accepted})"
    ));
}

fn build_forward_ws_request(
    url: &str,
    access_token: Option<&str>,
) -> anyhow::Result<HttpRequest<()>> {
    let normalized = normalize_ws_request_url(url)?;
    let mut req = normalized
        .into_client_request()
        .map_err(|e| anyhow::anyhow!("构造正向 WS 请求失败: {e}"))?;
    if let Some(tok) = access_token.map(str::trim).filter(|s| !s.is_empty()) {
        let val = HeaderValue::from_str(&format!("Bearer {tok}"))
            .map_err(|e| anyhow::anyhow!("access_token 包含非法请求头字符: {e}"))?;
        req.headers_mut()
            .insert(axum::http::header::AUTHORIZATION, val);
    }
    Ok(req)
}

async fn run_forward_ws_client(mut st: SessionCtx) {
    let Some(raw_url) = st.cfg.forward_url.clone() else {
        st.telemetry.record_error("forward_ws 缺少 forward_url");
        return;
    };
    let clean_url = sanitize_log_text(&raw_url);
    let mut backoff_secs = 1u64;

    loop {
        if *st.shutdown_rx.borrow() {
            break;
        }
        let req = match build_forward_ws_request(&raw_url, st.cfg.access_token.as_deref()) {
            Ok(r) => r,
            Err(e) => {
                st.telemetry.record_error(format!("{e}"));
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    _ = st.shutdown_rx.changed() => break,
                }
                backoff_secs = (backoff_secs * 2).min(30);
                continue;
            }
        };

        let connect_fut =
            tokio::time::timeout(HANDSHAKE_TIMEOUT, tokio_tungstenite::connect_async(req));
        let connect_res = tokio::select! {
            _ = st.shutdown_rx.changed() => break,
            res = connect_fut => res,
        };

        match connect_res {
            Ok(Ok((ws, _))) => {
                backoff_secs = 1;
                st.telemetry.clear_error();
                tracing::info!(url = %clean_url, account = %st.cfg.account, "正向 WS 已连接协议端");
                st.telemetry.push_log(format!(
                    "正向 WS 已连接协议端: {clean_url} (mode={})",
                    st.cfg.mode.as_str()
                ));

                let (conn_id, mut down_rx) = register_local_connection(&st).await;
                let (mut sink, mut stream) = ws.split();
                let mut accepted = 0u64;

                loop {
                    if *st.shutdown_rx.borrow() {
                        let _ = sink.send(WsMsg::Close(None)).await;
                        break;
                    }
                    tokio::select! {
                        _ = st.shutdown_rx.changed() => {
                            let _ = sink.send(WsMsg::Close(None)).await;
                            break;
                        }
                        incoming = stream.next() => match incoming {
                            Some(Ok(WsMsg::Text(t))) => {
                                if let FrameDisposition::ReplyLocal(reply) = process_incoming_text(t.to_string(), &st, &mut accepted).await
                                    && sink.send(WsMsg::Text(reply.into())).await.is_err()
                                {
                                    break;
                                }
                            }
                            Some(Ok(WsMsg::Binary(b))) => {
                                if let Ok(s) = std::str::from_utf8(&b)
                                    && let FrameDisposition::ReplyLocal(reply) = process_incoming_text(s.to_string(), &st, &mut accepted).await
                                    && sink.send(WsMsg::Text(reply.into())).await.is_err()
                                {
                                    break;
                                }
                            }
                            Some(Ok(WsMsg::Ping(p))) => {
                                if sink.send(WsMsg::Pong(p)).await.is_err() {
                                    break;
                                }
                            }
                            None | Some(Ok(WsMsg::Close(_))) | Some(Err(_)) => break,
                            _ => {}
                        },
                        Some(frame) = down_rx.recv() => {
                            if st.cfg.mode == RelayMode::ReceiveOnly {
                                st.stats.blocked_sends.fetch_add(1, Ordering::Relaxed);
                                st.telemetry.push_log("[AUDIT] receive_only 模式拦截下行发送动作帧");
                                continue;
                            }
                            if sink.send(WsMsg::Text(frame.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                }

                unregister_local_connection(&st, conn_id).await;
                tracing::warn!(url = %clean_url, accepted, "正向 WS 已断开，准备退避重连");
                st.telemetry.push_log(format!(
                    "正向 WS 断开 (accepted={accepted})，{backoff_secs}s 后重连: {clean_url}"
                ));
            }
            Ok(Err(e)) => {
                tracing::warn!(url = %clean_url, "正向 WS 连接失败: {e}");
                st.telemetry
                    .record_error(format!("正向 WS 连接失败 ({clean_url}): {e}"));
            }
            Err(_) => {
                tracing::warn!(url = %clean_url, "正向 WS 握手超时");
                st.telemetry
                    .record_error(format!("正向 WS 握手超时 ({clean_url})"));
            }
        }

        if *st.shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
            _ = st.shutdown_rx.changed() => break,
        }
        backoff_secs = (backoff_secs * 2).min(30);
    }
}

struct BridgeContext {
    url: String,
    cfg: Arc<RelayConfig>,
    stats: Arc<RelayStats>,
    local: Arc<Mutex<Option<LocalSlot>>>,
    up_rx: mpsc::Receiver<String>,
    telemetry: Arc<RuntimeTelemetry>,
    shutdown_rx: watch::Receiver<bool>,
}

fn build_upstream_request(url: &str, cfg: &RelayConfig) -> anyhow::Result<HttpRequest<()>> {
    let normalized = normalize_ws_request_url(url)?;
    let mut req = normalized
        .into_client_request()
        .map_err(|e| anyhow::anyhow!("构造上游 WS 请求失败: {e}"))?;
    let headers = req.headers_mut();
    match cfg.outbound_auth() {
        Some(OutboundAuth::CollectorToken(tok)) => {
            let val = HeaderValue::from_str(tok)
                .map_err(|e| anyhow::anyhow!("collector token 包含非法字符: {e}"))?;
            headers.insert(HeaderName::from_static("x-collector-token"), val);
        }
        Some(OutboundAuth::BearerToken(tok)) => {
            let val = HeaderValue::from_str(&format!("Bearer {tok}"))
                .map_err(|e| anyhow::anyhow!("bearer token 包含非法字符: {e}"))?;
            headers.insert(axum::http::header::AUTHORIZATION, val);
        }
        None => {}
    }
    headers.insert(
        HeaderName::from_static("x-onebot-mode"),
        HeaderValue::from_static(cfg.mode.as_str()),
    );
    headers.insert(
        HeaderName::from_static("x-onebot-push"),
        HeaderValue::from_static(if cfg.use_for_push { "1" } else { "0" }),
    );
    headers.insert(
        HeaderName::from_static("x-onebot-bot"),
        HeaderValue::from_static(if cfg.bot_enabled { "1" } else { "0" }),
    );
    if cfg.mode == RelayMode::Bidirectional {
        headers.insert(
            HeaderName::from_static("x-onebot-relay-ingested"),
            HeaderValue::from_static("1"),
        );
    }
    Ok(req)
}

/// 维持到服务端 /onebot/{account} 的上游 WS：下行转发动作，上行回传回执与（可选）机器人事件。
async fn bridge(ctx: BridgeContext) {
    let BridgeContext {
        url,
        cfg,
        stats,
        local,
        mut up_rx,
        telemetry,
        mut shutdown_rx,
    } = ctx;
    if cfg.mode == RelayMode::ReceiveOnly {
        return;
    }

    let clean_url = sanitize_log_text(&url);
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let req = match build_upstream_request(&url, &cfg) {
            Ok(r) => r,
            Err(e) => {
                telemetry.record_error(format!("{e}"));
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                    _ = shutdown_rx.changed() => break,
                }
                continue;
            }
        };

        let connect_fut =
            tokio::time::timeout(HANDSHAKE_TIMEOUT, tokio_tungstenite::connect_async(req));
        let connect_res = tokio::select! {
            _ = shutdown_rx.changed() => break,
            res = connect_fut => res,
        };

        match connect_res {
            Ok(Ok((ws, _))) => {
                telemetry.upstream_connected.store(true, Ordering::Relaxed);
                tracing::info!(url = %clean_url, mode = %cfg.mode.as_str(), "上游已连接");
                telemetry.push_log(format!("上游已连接: {clean_url}"));
                let (mut sink, mut stream) = ws.split();
                loop {
                    tokio::select! {
                        _ = shutdown_rx.changed() => {
                            let _ = sink.send(WsMsg::Close(None)).await;
                            telemetry.upstream_connected.store(false, Ordering::Relaxed);
                            return;
                        }
                        incoming = stream.next() => match incoming {
                            Some(Ok(WsMsg::Text(t))) => {
                                let _ = dispatch_downstream(
                                    &local,
                                    cfg.mode,
                                    &stats,
                                    &telemetry,
                                    t.to_string(),
                                )
                                .await;
                            }
                            Some(Ok(WsMsg::Ping(p))) => {
                                let _ = sink.send(WsMsg::Pong(p)).await;
                            }
                            None | Some(Ok(WsMsg::Close(_))) | Some(Err(_)) => break,
                            _ => {}
                        },
                        out = up_rx.recv() => match out {
                            Some(frame) => {
                                if sink.send(WsMsg::Text(frame.into())).await.is_err() {
                                    break;
                                }
                            }
                            None => {
                                telemetry.upstream_connected.store(false, Ordering::Relaxed);
                                return;
                            }
                        },
                    }
                }
                telemetry.upstream_connected.store(false, Ordering::Relaxed);
                tracing::warn!(url = %clean_url, "上游断开，准备重连");
                telemetry.push_log(format!("上游断开，准备重连: {clean_url}"));
            }
            Ok(Err(e)) => {
                telemetry.upstream_connected.store(false, Ordering::Relaxed);
                tracing::warn!(url = %clean_url, "上游连接失败: {e}");
                telemetry.record_error(format!("上游连接失败 ({clean_url}): {e}"));
            }
            Err(_) => {
                telemetry.upstream_connected.store(false, Ordering::Relaxed);
                tracing::warn!(url = %clean_url, "上游连接超时");
                telemetry.record_error(format!("上游连接超时 ({clean_url})"));
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            _ = shutdown_rx.changed() => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group_event() -> Event {
        serde_json::from_value(json!({
            "post_type": "message",
            "message_type": "group",
            "self_id": 10000,
            "group_id": 20000,
            "user_id": 30000,
            "message_id": 40000,
            "time": 1_700_000_000,
            "message": [{"type": "text", "data": {"text": "在吗"}}],
            "raw_message": "在吗",
            "sender": {"nickname": "小明", "card": "甲"}
        }))
        .expect("group event")
    }

    #[test]
    fn group_event_maps_to_ingest_request() {
        let (key, body) = build_ingest(&group_event()).expect("message event");
        assert_eq!(body["scope"], "group");
        assert_eq!(body["external_id"], "20000");
        assert_eq!(body["messages"][0]["text"], "在吗");
        assert_eq!(body["messages"][0]["sender_name"], "甲");
        assert_eq!(body["messages"][0]["self_id"], "10000");
        assert_eq!(key, "10000:group:20000:40000");
    }

    #[test]
    fn same_event_twice_gets_same_key() {
        let ev = group_event();
        assert_eq!(build_ingest(&ev).unwrap().0, build_ingest(&ev).unwrap().0);
    }

    #[test]
    fn private_event_uses_user_id_as_source() {
        let ev: Event = serde_json::from_value(json!({
            "post_type": "message",
            "message_type": "private",
            "self_id": 10000,
            "user_id": 30000,
            "message_id": "abc",
            "time": 1_700_000_000,
            "message": "hi",
            "raw_message": "hi",
            "sender": {"nickname": "小明"}
        }))
        .unwrap();
        let (key, body) = build_ingest(&ev).expect("private event");
        assert_eq!(body["scope"], "private");
        assert_eq!(body["external_id"], "30000");
        assert_eq!(key, "10000:private:30000:abc");
    }

    #[test]
    fn non_message_event_is_skipped() {
        let ev: Event = serde_json::from_value(json!({
            "post_type": "meta_event",
            "meta_event_type": "lifecycle",
            "self_id": 10000
        }))
        .unwrap();
        assert!(build_ingest(&ev).is_none());
    }

    #[test]
    fn sanitize_log_text_redacts_tokens_and_debug_redacts_secrets() {
        let raw = "upstream=wss://example.com/onebot/small?access_token=secret123&foo=bar";
        assert_eq!(
            sanitize_log_text(raw),
            "upstream=wss://example.com/onebot/small?access_token=***&foo=bar"
        );
        let tail = "wss://example.com/ws?access_token=onlytoken";
        assert_eq!(
            sanitize_log_text(tail),
            "wss://example.com/ws?access_token=***"
        );
        let bearer_dirty = "Authorization: Bearer my-jwt-secret-999, bearer_token=btok-abc";
        let bearer_clean = sanitize_log_text(bearer_dirty);
        assert!(!bearer_clean.contains("my-jwt-secret-999"));
        assert!(!bearer_clean.contains("btok-abc"));

        let cfg = RelayConfig {
            server: "https://hub.example.org/?access_token=secret_srv_tok".into(),
            token: Some("col-secret-1".into()),
            bearer_token: Some("jwt-secret-2".into()),
            upstream: Some("wss://example.com/onebot/small?access_token=secret_url_tok&v=1".into()),
            forward_url: Some("ws://127.0.0.1:3001/?access_token=secret_fw_tok".into()),
            access_token: Some("ob-secret-3".into()),
            ..Default::default()
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("col-secret-1"));
        assert!(!dbg.contains("jwt-secret-2"));
        assert!(!dbg.contains("ob-secret-3"));
        assert!(!dbg.contains("secret_url_tok"));
        assert!(!dbg.contains("secret_fw_tok"));
        assert!(!dbg.contains("secret_srv_tok"));
        assert!(dbg.contains("<redacted>"));
        assert!(dbg.contains("access_token=***"));
    }

    #[tokio::test]
    async fn bearer_token_sends_authorization_bearer_when_collector_token_absent() {
        use axum::routing::post;
        type ReqLog = Arc<Mutex<Vec<(Option<String>, Option<String>, String)>>>;
        type UpHdr = Arc<Mutex<Option<(Option<String>, Option<String>)>>>;

        let captured: ReqLog = Arc::new(Mutex::new(Vec::new()));
        let captured_up: UpHdr = Arc::new(Mutex::new(None));

        #[derive(Clone)]
        struct AuthState {
            reqs: ReqLog,
            up: UpHdr,
        }

        let st = AuthState {
            reqs: captured.clone(),
            up: captured_up.clone(),
        };
        let app = Router::new()
            .route(
                "/api/ingest",
                post(|State(st): State<AuthState>, headers: HeaderMap| async move {
                    let xtok = headers
                        .get("x-collector-token")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    st.reqs.lock().await.push((xtok, auth, "ingest".into()));
                    Json(json!({"ok": true}))
                }),
            )
            .route(
                "/onebot/{account}",
                get(
                    |State(st): State<AuthState>, headers: HeaderMap, ws: WebSocketUpgrade| async move {
                        let xtok = headers
                            .get("x-collector-token")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        *st.up.lock().await = Some((xtok, auth));
                        ws.on_upgrade(|_sock| async {})
                    },
                ),
            )
            .with_state(st);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let mut cfg = RelayConfig {
            server: format!("http://{addr}"),
            token: None,
            bearer_token: Some("jwt-session-xyz".into()),
            account: "small".into(),
            ..Default::default()
        };
        post_one(&client, &cfg, "{}").await.unwrap();

        // 有独立 collector_token 时优先 X-Collector-Token
        cfg.token = Some("col-tok-priority".into());
        post_one(&client, &cfg, "{}").await.unwrap();

        let reqs = captured.lock().await.clone();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].0, None);
        assert_eq!(reqs[0].1.as_deref(), Some("Bearer jwt-session-xyz"));
        assert_eq!(reqs[1].0.as_deref(), Some("col-tok-priority"));
        assert_eq!(reqs[1].1, None);

        // 上游 WS 连 /onebot/{account} 在无独立 token 时使用 Authorization: Bearer
        let dir =
            std::env::temp_dir().join(format!("flashhub-relay-bearer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ws_cfg = RelayConfig {
            listen: "127.0.0.1:0".into(),
            db: dir.join("relay.sqlite"),
            server: format!("http://{addr}"),
            token: None,
            bearer_token: Some("jwt-session-xyz".into()),
            account: "small".into(),
            mode: RelayMode::Bidirectional,
            ..Default::default()
        };
        let handle = start_relay(ws_cfg).await.unwrap();
        for _ in 0..30 {
            if captured_up.lock().await.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        let up = captured_up.lock().await.clone().unwrap();
        assert_eq!(up.0, None);
        assert_eq!(up.1.as_deref(), Some("Bearer jwt-session-xyz"));
        handle.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_toml_deserializes_with_mode_defaults_and_aliases() {
        let big_toml = r#"
listen = "127.0.0.1:6198"
db = "relay.sqlite"
server = "https://hub.example.org:8443"
account = "big"
"#;
        let big_cfg: RelayConfig = toml::from_str(big_toml).unwrap();
        assert_eq!(big_cfg.mode, RelayMode::ReceiveOnly);
        assert_eq!(big_cfg.transport, RelayTransport::ReverseWs);
        assert!(!big_cfg.use_for_push);
        assert!(!big_cfg.bot_enabled);

        let small_toml = r#"
listen = "127.0.0.1:6198"
db = "relay.sqlite"
server = "https://hub.example.org:8443"
account = "small"
"#;
        let small_cfg: RelayConfig = toml::from_str(small_toml).unwrap();
        assert_eq!(small_cfg.mode, RelayMode::Bidirectional);
        assert!(small_cfg.use_for_push);
        assert!(small_cfg.bot_enabled);

        let alias_toml = r#"
db = "relay.sqlite"
server = "https://hub.example.org:8443"
mode = "readonly"
use_for_push = true
bot_enabled = true
"#;
        let alias_cfg: RelayConfig = toml::from_str(alias_toml).unwrap();
        assert_eq!(alias_cfg.mode, RelayMode::ReceiveOnly);
        assert!(!alias_cfg.use_for_push);
        assert!(!alias_cfg.bot_enabled);
        assert_eq!(alias_cfg.listen, "127.0.0.1:6198");

        let fw_toml = r#"
db = "fw.sqlite"
server = "https://hub.example.org:8443"
transport = "forward_ws"
forward_url = "ws://127.0.0.1:3001"
"#;
        let fw_cfg: RelayConfig = toml::from_str(fw_toml).unwrap();
        assert_eq!(fw_cfg.transport, RelayTransport::ForwardWs);
        assert!(fw_cfg.listen.is_empty());
    }

    #[test]
    fn derive_upstream_url_maps_http_and_https() {
        assert_eq!(
            derive_upstream_url("https://hub.example.org:8443/", "bot-1").as_deref(),
            Some("wss://hub.example.org:8443/onebot/bot-1")
        );
        assert_eq!(
            derive_upstream_url("http://127.0.0.1:8080/sub/", "small").as_deref(),
            Some("ws://127.0.0.1:8080/sub/onebot/small")
        );
    }

    #[tokio::test]
    async fn start_relay_serves_healthz_redacts_logs_and_stops_cleanly() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "flashhub-relay-runtime-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = RelayConfig {
            listen: "127.0.0.1:0".into(),
            db: dir.join("relay.sqlite"),
            server: "http://127.0.0.1:9".into(),
            token: Some("collector-secret".into()),
            account: "small".into(),
            batch: 20,
            poll_secs: 60,
            upstream: Some("ws://127.0.0.1:9/ws?access_token=my-super-secret&v=1".into()),
            heartbeat_name: None,
            ..Default::default()
        };

        let handle = start_relay(cfg).await.expect("start_relay succeeds");
        let addr = handle.local_addr();

        let resp = reqwest::get(format!("http://{addr}/healthz"))
            .await
            .expect("healthz reachable");
        assert!(resp.status().is_success());
        let body: Value = resp.json().await.expect("json healthz");
        assert_eq!(body["ok"], true);
        assert_eq!(body["account"], "small");
        assert_eq!(body["mode"], "bidirectional");
        assert_eq!(body["transport"], "reverse_ws");

        let logs = handle.recent_logs();
        let joined = logs.join("\n");
        assert!(
            !joined.contains("my-super-secret"),
            "logs leaked access_token: {joined}"
        );
        assert!(
            !joined.contains("collector-secret"),
            "logs leaked collector_token: {joined}"
        );
        assert!(joined.contains("access_token=***"));

        handle.stop().await;

        // 停止后端口应已释放，可立即再次绑定
        let rebound = tokio::net::TcpListener::bind(addr).await;
        assert!(rebound.is_ok(), "port should be released after stop");
        drop(rebound);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stop_exits_promptly_when_upstream_handshake_stalls() {
        // 接受 TCP 连接但永不回复 WS 握手，模拟上游黑洞
        let blackhole = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bh_addr = blackhole.local_addr().unwrap();
        let _accept_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = blackhole.accept().await {
                held.push(stream);
            }
        });

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "flashhub-relay-blackhole-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = RelayConfig {
            listen: "127.0.0.1:0".into(),
            db: dir.join("relay.sqlite"),
            server: "http://127.0.0.1:9".into(),
            token: Some("collector-secret".into()),
            account: "small".into(),
            batch: 20,
            poll_secs: 60,
            upstream: Some(format!("ws://{bh_addr}/onebot/small")),
            heartbeat_name: None,
            ..Default::default()
        };

        let handle = start_relay(cfg).await.expect("start_relay succeeds");
        tokio::time::sleep(Duration::from_millis(50)).await;

        // stop() 应在 1 秒内返回，不等待 10 秒握手超时
        tokio::time::timeout(Duration::from_secs(2), handle.stop())
            .await
            .expect("stop should abort stalled upstream handshake promptly");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_ws_request_url_appends_root_slash_when_missing() {
        assert_eq!(
            normalize_ws_request_url("ws://127.0.0.1:3001?access_token=abc").unwrap(),
            "ws://127.0.0.1:3001/?access_token=abc"
        );
        assert_eq!(
            normalize_ws_request_url("wss://hub.example.org").unwrap(),
            "wss://hub.example.org/"
        );
        let req = build_forward_ws_request("ws://127.0.0.1:3001?access_token=abc", None).unwrap();
        assert_eq!(req.uri().path(), "/");
        assert_eq!(
            req.uri().path_and_query().map(|pq| pq.as_str()),
            Some("/?access_token=abc")
        );
    }

    #[test]
    fn classify_http_error_chain_translates_tls_reset_and_redacts_secrets() {
        let reset = classify_http_error_chain(
            false,
            true,
            &[
                "error sending request for url".into(),
                "TLS handshake eof (os error 10054)".into(),
            ],
        );
        assert!(reset.contains("TLS 握手被远端或中间网络重置"));

        // rustls 的原话是「peer closed connection without sending TLS close_notify: ...#unexpected-eof」，
        // 连字符版本与空格版本都必须翻译成本地化提示，而不是落回原始报错。
        let close_notify_missing = classify_http_error_chain(
            false,
            false,
            &[
                "error sending request".into(),
                "peer closed connection without sending TLS close_notify: https://docs.rs/rustls/0.23.35/rustls/enum.Error.html#unexpected-eof".into(),
            ],
        );
        assert!(close_notify_missing.contains("TLS 握手被远端或中间网络重置"));
        assert!(!close_notify_missing.contains("docs.rs"));

        let x509_err = classify_http_error_chain(false, true, &["x509 verification error".into()]);
        assert!(x509_err.contains("TLS 证书校验失败"));

        let non_cert_substr = classify_http_error_chain(
            false,
            false,
            &["error sending request for url (https://concert.example.org/uncertain)".into()],
        );
        assert!(!non_cert_substr.contains("TLS 证书校验失败"));
        assert!(non_cert_substr.contains("请求服务端失败"));

        let fallback = classify_http_error_chain(
            false,
            false,
            &["Bearer secret-jwt-xyz access_token=secret_tok".into()],
        );
        assert!(!fallback.contains("secret-jwt-xyz"));
        assert!(!fallback.contains("secret_tok"));
    }
}
