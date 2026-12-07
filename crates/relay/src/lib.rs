//! 采集端本地转存（Q5）：OneBot 事件先落 SQLite，再由后台任务转发到服务端 `/api/ingest`。
//!
//! 协议端（SnowLuma 等）把反向 WS 指向本进程（或内嵌运行态）；本模块只做三件事：
//! 1. 收事件，`normalize` 成与服务端同构的 ingest 请求，`outbox` 去重入队；
//! 2. 后台按退避阶梯重发，服务端恢复后自动补齐；
//! 3. 提供 `/healthz` 暴露队列深度，并在配置 `heartbeat_name` 时向服务端汇报采集器心跳。
//!
//! 这里不保存任何密钥；`token` 仅用于请求头，日志会自动脱敏查询参数中的 `access_token`。

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use flash_hub_core::ingest::normalize;
use flash_hub_core::onebot::event::Event;
use flash_hub_core::outbox;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMsg;

const MAX_LOG_ENTRIES: usize = 80;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);

/// 运行配置，来自 TOML 或桌面端组装。
#[derive(Debug, Clone, Deserialize)]
pub struct RelayConfig {
    /// 监听地址，默认只绑本机。
    #[serde(default = "default_listen")]
    pub listen: String,
    /// 本地队列文件；相对路径以配置文件所在目录为准。
    pub db: PathBuf,
    /// 服务端根地址，例如 https://flashhub.example.com:8443
    pub server: String,
    /// 采集令牌（服务端 x-collector-token）。
    #[serde(default)]
    pub token: Option<String>,
    /// 只接受这个账号路径：small / big。
    #[serde(default = "default_account")]
    pub account: String,
    /// 单批最多转发条数。
    #[serde(default = "default_batch")]
    pub batch: i64,
    /// 空闲轮询间隔（秒）。
    #[serde(default = "default_poll")]
    pub poll_secs: u64,
    /// 上游服务端的 OneBot 反向 WS 地址；设置后本进程同时充当协议端，
    /// 让服务端的推送 / 问答动作仍能下发给本地协议端。
    #[serde(default)]
    pub upstream: Option<String>,
    /// 可选采集器心跳名；非空且 `token` 非空时每 30 秒向服务端汇报心跳。
    #[serde(default)]
    pub heartbeat_name: Option<String>,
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
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.server.trim().is_empty() {
            anyhow::bail!("server 不能为空");
        }
        if self.batch <= 0 {
            anyhow::bail!("batch 必须为正数");
        }
        if self.account.trim().is_empty() {
            anyhow::bail!("account 不能为空");
        }
        Ok(())
    }
}

/// 累计计数，供 /healthz 展示。
#[derive(Debug, Default)]
pub struct RelayStats {
    pub forwarded: AtomicU64,
    pub failed: AtomicU64,
    pub dead: AtomicU64,
}

#[derive(Debug, Default)]
struct RuntimeTelemetry {
    last_heartbeat_at: AtomicI64,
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

/// 脱敏日志与 URL 中的 `access_token=...` 查询参数。
pub fn sanitize_log_text(input: &str) -> String {
    const NEEDLE: &str = "access_token=";
    let lower = input.to_ascii_lowercase();
    if !lower.contains(NEEDLE) {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(NEEDLE) {
        let start = cursor + rel;
        let val_start = start + NEEDLE.len();
        out.push_str(&input[cursor..val_start]);
        out.push_str("***");

        let rest = &input[val_start..];
        let val_len = rest
            .find(|c: char| {
                c == '&' || c == '#' || c.is_whitespace() || matches!(c, '"' | '\'' | ')')
            })
            .unwrap_or(rest.len());
        cursor = val_start + val_len;
    }
    out.push_str(&input[cursor..]);
    out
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
    if let Some(t) = cfg.token.as_deref()
        && !t.trim().is_empty()
    {
        req = req.header("x-collector-token", t);
    }
    let resp = req.body(payload.to_string()).send().await?;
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
    pub pending: i64,
    pub dead: i64,
    pub forwarded: u64,
    pub failed: u64,
}

/// 组装健康信息。
pub async fn health(pool: &SqlitePool, cfg: &RelayConfig, stats: &RelayStats) -> Health {
    let s = outbox::stats(pool).await.unwrap_or_default();
    Health {
        ok: s.dead == 0,
        account: cfg.account.clone(),
        pending: s.pending,
        dead: s.dead,
        forwarded: stats.forwarded.load(Ordering::Relaxed),
        failed: stats.failed.load(Ordering::Relaxed),
    }
}

#[derive(Clone)]
struct AppState {
    cfg: Arc<RelayConfig>,
    pool: SqlitePool,
    stats: Arc<RelayStats>,
    telemetry: Arc<RuntimeTelemetry>,
    /// 最近一次事件里的 self_id，供 action 回包使用。
    self_id: Arc<AtomicI64>,
    /// 当前本地连接的下行通道：上游动作帧写这里。
    local: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    /// 本地连接的回复帧写这里，由 bridge 转给上游。
    up_tx: mpsc::Sender<String>,
    shutdown_rx: watch::Receiver<bool>,
}

/// 可优雅停止的内嵌运行态句柄。
pub type RelayRuntime = RelayHandle;

/// 内嵌 relay 运行时句柄，提供健康状态、脱敏日志与优雅停止控制。
pub struct RelayHandle {
    cfg: Arc<RelayConfig>,
    pool: SqlitePool,
    stats: Arc<RelayStats>,
    telemetry: Arc<RuntimeTelemetry>,
    local_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl RelayHandle {
    /// 实际绑定的本地监听地址。
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// 读取当前队列与转发健康状态。
    pub async fn health(&self) -> Health {
        health(&self.pool, &self.cfg, &self.stats).await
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

    /// 发送优雅停止信号，等待任务结束并释放监听端口与 SQLite 连接池。
    pub async fn stop(self) {
        let _ = self.shutdown_tx.send(true);
        self.telemetry.push_log("正在停止 relay 服务...");
        for handle in self.tasks {
            let _ = handle.await;
        }
        self.pool.close().await;
        self.telemetry.push_log("relay 已停止");
    }
}

/// 启动可嵌入的 relay 运行时；先绑定监听端口，再拉起服务、转发、上游桥接与心跳任务。
pub async fn start_relay(cfg: RelayConfig) -> anyhow::Result<RelayHandle> {
    cfg.validate()?;
    let listener = tokio::net::TcpListener::bind(&cfg.listen)
        .await
        .map_err(|e| anyhow::anyhow!("监听 {} 失败: {e}", cfg.listen))?;
    let local_addr = listener.local_addr()?;

    let pool = flash_hub_core::store::open(&cfg.db).await?;
    outbox::init(&pool).await?;

    let cfg = Arc::new(cfg);
    let stats = Arc::new(RelayStats::default());
    let telemetry = Arc::new(RuntimeTelemetry::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let (up_tx, up_rx) = mpsc::channel::<String>(256);
    let local: Arc<Mutex<Option<mpsc::Sender<String>>>> = Arc::new(Mutex::new(None));

    let mut tasks = Vec::new();
    tasks.push(tokio::spawn(run_forwarder_with_shutdown(
        pool.clone(),
        cfg.clone(),
        stats.clone(),
        Some(telemetry.clone()),
        shutdown_rx.clone(),
    )));

    if let Some(url) = cfg
        .upstream
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tasks.push(tokio::spawn(bridge(
            url.to_string(),
            local.clone(),
            up_rx,
            telemetry.clone(),
            shutdown_rx.clone(),
        )));
    }

    if let (Some(name), Some(token)) = (
        cfg.heartbeat_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        cfg.token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        tasks.push(tokio::spawn(run_heartbeat(HeartbeatContext {
            pool: pool.clone(),
            cfg: cfg.clone(),
            stats: stats.clone(),
            local_addr,
            name: name.to_string(),
            token: token.to_string(),
            telemetry: telemetry.clone(),
            shutdown_rx: shutdown_rx.clone(),
        })));
    }

    let state = AppState {
        cfg: cfg.clone(),
        pool: pool.clone(),
        stats: stats.clone(),
        telemetry: telemetry.clone(),
        self_id: Arc::new(AtomicI64::new(0)),
        local,
        up_tx,
        shutdown_rx: shutdown_rx.clone(),
    };
    let app = Router::new()
        .route("/onebot/{account}", get(onebot_ws))
        .route("/healthz", get(healthz))
        .with_state(state);

    let mut server_shutdown = shutdown_rx;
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

    let upstream_display = cfg
        .upstream
        .as_deref()
        .map(sanitize_log_text)
        .unwrap_or_else(|| "none".into());
    tracing::info!(
        listen = %local_addr,
        server = %cfg.server,
        db = %cfg.db.display(),
        account = %cfg.account,
        upstream = %upstream_display,
        "relay 已启动"
    );
    telemetry.push_log(format!(
        "relay 已启动: listen={local_addr} account={} server={} upstream={upstream_display}",
        cfg.account, cfg.server
    ));

    Ok(RelayHandle {
        cfg,
        pool,
        stats,
        telemetry,
        local_addr,
        shutdown_tx,
        tasks,
    })
}

struct HeartbeatContext {
    pool: SqlitePool,
    cfg: Arc<RelayConfig>,
    stats: Arc<RelayStats>,
    local_addr: SocketAddr,
    name: String,
    token: String,
    telemetry: Arc<RuntimeTelemetry>,
    shutdown_rx: watch::Receiver<bool>,
}

async fn run_heartbeat(ctx: HeartbeatContext) {
    let HeartbeatContext {
        pool,
        cfg,
        stats,
        local_addr,
        name,
        token,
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
                "listen": local_addr.to_string(),
                "account": cfg.account,
            }
        });

        match client
            .post(&url)
            .header("x-collector-token", &token)
            .json(&body)
            .send()
            .await
        {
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
                tracing::warn!("采集器心跳发送失败: {e}");
                telemetry.record_error(format!("心跳上报失败: {e}"));
            }
        }
    }
}

async fn healthz(State(st): State<AppState>) -> Json<Health> {
    Json(health(&st.pool, &st.cfg, &st.stats).await)
}

async fn onebot_ws(
    ws: WebSocketUpgrade,
    AxumPath(account): AxumPath<String>,
    State(st): State<AppState>,
) -> impl IntoResponse {
    if account != st.cfg.account {
        tracing::warn!(%account, want = %st.cfg.account, "账号路径不匹配，拒绝接入");
        st.telemetry.push_log(format!(
            "拒绝未匹配账号接入: account={account} want={}",
            st.cfg.account
        ));
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    ws.on_upgrade(move |socket| handle_socket(socket, st))
        .into_response()
}

async fn handle_socket(mut socket: WebSocket, mut st: AppState) {
    tracing::info!(account = %st.cfg.account, "协议端已连接");
    st.telemetry
        .push_log(format!("协议端已连接 (account={})", st.cfg.account));
    let (down_tx, mut down_rx) = mpsc::channel::<String>(256);
    *st.local.lock().await = Some(down_tx);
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
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };

                // 协议端发起的 action 请求：本地直接应答，避免客户端等超时。
                if let Some(action) = v.get("action").and_then(Value::as_str) {
                    let echo = v.get("echo").cloned().unwrap_or(Value::Null);
                    let sid = st.self_id.load(Ordering::Relaxed);
                    let reply = if action == "get_login_info" {
                        json!({"status": "ok", "retcode": 0, "data": {"user_id": sid, "nickname": "relay"}, "echo": echo})
                    } else {
                        json!({"status": "ok", "retcode": 0, "data": {}, "echo": echo})
                    };
                    if socket.send(Message::Text(reply.to_string().into())).await.is_err() {
                        break;
                    }
                    continue;
                }

                // 带 echo 的响应帧：属于上游动作，原样回给服务端。
                if v.get("echo").is_some() {
                    let _ = st.up_tx.try_send(text);
                    continue;
                }

                match serde_json::from_str::<Event>(&text) {
                    Ok(ev) => {
                        match &ev {
                            Event::Message(me) if me.self_id != 0 => {
                                st.self_id.store(me.self_id, Ordering::Relaxed);
                            }
                            Event::MetaEvent(m) if m.self_id != 0 => {
                                st.self_id.store(m.self_id, Ordering::Relaxed);
                            }
                            _ => {}
                        }
                        if let Some((key, payload)) = build_ingest(&ev) {
                            match outbox::enqueue(&st.pool, &key, &payload.to_string(), now_ms()).await {
                                Ok(true) => {
                                    accepted += 1;
                                    tracing::debug!(%key, "事件已入队");
                                }
                                Ok(false) => {}
                                Err(e) => {
                                    tracing::warn!(%key, "入队失败: {e}");
                                    st.telemetry.record_error(format!("入队失败 ({key}): {e}"));
                                }
                            }
                        }
                    }
                    Err(e) => tracing::debug!("忽略无法解析的帧: {e}"),
                }
            }
            Some(frame) = down_rx.recv() => {
                if socket.send(Message::Text(frame.into())).await.is_err() {
                    break;
                }
            }
        }
    }

    *st.local.lock().await = None;
    tracing::info!(accepted, "协议端断开");
    st.telemetry
        .push_log(format!("协议端断开 (accepted={accepted})"));
}

/// 维持到服务端 /onebot/{account} 的上游 WS：下行转发动作，上行回传回执。
async fn bridge(
    url: String,
    local: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    mut up_rx: mpsc::Receiver<String>,
    telemetry: Arc<RuntimeTelemetry>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let clean_url = sanitize_log_text(&url);
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let connect_fut = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(&url),
        );
        let connect_res = tokio::select! {
            _ = shutdown_rx.changed() => break,
            res = connect_fut => res,
        };

        match connect_res {
            Ok(Ok((ws, _))) => {
                tracing::info!(url = %clean_url, "上游已连接");
                telemetry.push_log(format!("上游已连接: {clean_url}"));
                let (mut sink, mut stream) = ws.split();
                loop {
                    tokio::select! {
                        _ = shutdown_rx.changed() => {
                            let _ = sink.send(WsMsg::Close(None)).await;
                            return;
                        }
                        incoming = stream.next() => match incoming {
                            Some(Ok(WsMsg::Text(t))) => {
                                let tx = local.lock().await.clone();
                                if let Some(tx) = tx {
                                    let _ = tx.send(t.to_string()).await;
                                }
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
                            None => return,
                        },
                    }
                }
                tracing::warn!(url = %clean_url, "上游断开，准备重连");
                telemetry.push_log(format!("上游断开，准备重连: {clean_url}"));
            }
            Ok(Err(e)) => {
                tracing::warn!(url = %clean_url, "上游连接失败: {e}");
                telemetry.record_error(format!("上游连接失败 ({clean_url}): {e}"));
            }
            Err(_) => {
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
    fn sanitize_log_text_redacts_access_token_query_param() {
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
        };

        let handle = start_relay(cfg).await.expect("start_relay succeeds");
        tokio::time::sleep(Duration::from_millis(50)).await;

        // stop() 应在 1 秒内返回，不等待 10 秒握手超时
        tokio::time::timeout(Duration::from_secs(2), handle.stop())
            .await
            .expect("stop should abort stalled upstream handshake promptly");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
