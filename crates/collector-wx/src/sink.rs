//! 微信增量出站通道：复用 `flash_hub_core::outbox` 断网队列，转发 `POST /api/ingest` 与 30s 心跳上报。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use flash_hub_core::outbox;
use regex::Regex;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::watch;

use crate::decode::DecodedWxMessage;
use crate::discover::now_ms;
use crate::{WxCapabilities, WxCollectorConfig};

pub const HEARTBEAT_NAME: &str = "win-wx-native";
const MAX_LOG_ENTRIES: usize = 80;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);

/// 锁定幂等键：`wx:{account}:{shard}:{local_id}`（永不变更，防止历史重入）。
pub fn make_idempotency_key(account: &str, shard: &str, local_id: i64) -> String {
    format!("wx:{account}:{shard}:{local_id}")
}

/// 组装 `/api/ingest` 请求体与去重键。
pub fn build_ingest_payload(account: &str, shard: &str, msg: &DecodedWxMessage) -> (String, Value) {
    let key = make_idempotency_key(account, shard, msg.local_id);
    let payload = json!({
        "platform": "wechat",
        "scope": msg.scope,
        "external_id": msg.external_id,
        "name": msg.chat_name,
        "messages": [{
            "message_id": key,
            "sender_id": msg.sender_id,
            "sender_name": msg.sender_name,
            "text": msg.text,
            "ts": msg.ts_ms,
            "segments": msg.segments,
            "self_id": account,
        }],
    });
    (key, payload)
}

/// 对日志和错误文本严格脱敏：遮罩 `x'<hex>'`、任意 >=32 位十六进制密钥/盐值、`collector_token` 与 `bearer_token`。
pub fn sanitize_wx_log(raw: &str) -> String {
    let mut text = raw.to_string();
    if let Ok(re_x) = Regex::new(r"(?i)x'[0-9a-f]{16,}'") {
        text = re_x.replace_all(&text, "x'***'").into_owned();
    }
    if let Ok(re_hex) = Regex::new(r"(?i)\b[0-9a-f]{32,}\b") {
        text = re_hex.replace_all(&text, "[REDACTED_HEX]").into_owned();
    }
    if let Ok(re_tok) =
        Regex::new(r"(?i)(collector_token|x-collector-token|bearer_token)\s*[:=]\s*[^\s,;]+")
    {
        text = re_tok.replace_all(&text, "$1=***").into_owned();
    }
    if let Ok(re_bearer) = Regex::new(r"(?i)bearer\s+[^\s,;]+") {
        text = re_bearer.replace_all(&text, "Bearer ***").into_owned();
    }
    text
}

fn apply_wx_auth(
    req: reqwest::RequestBuilder,
    collector_token: &str,
    bearer_token: Option<&str>,
) -> reqwest::RequestBuilder {
    if !collector_token.trim().is_empty() {
        req.header("x-collector-token", collector_token.trim())
    } else if let Some(bt) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        req.header(reqwest::header::AUTHORIZATION, format!("Bearer {bt}"))
    } else {
        req
    }
}

/// 采集器运行时遥测与脱敏日志环形缓冲。
#[derive(Debug, Default)]
pub struct WxTelemetry {
    pub forwarded: AtomicU64,
    pub failed: AtomicU64,
    pub last_heartbeat_at: AtomicI64,
    pub last_checked_at: AtomicI64,
    pub decrypted_dbs: AtomicU64,
    last_error: StdMutex<Option<String>>,
    logs: StdMutex<VecDeque<String>>,
    snapshot: StdMutex<RuntimeMetaSnapshot>,
}

#[derive(Debug, Clone, Default)]
pub struct RuntimeMetaSnapshot {
    pub wechat_running: bool,
    pub wechat_version: Option<String>,
    pub data_dir: Option<String>,
    pub account: Option<String>,
    pub key_source: String,
    pub capabilities: WxCapabilities,
}

impl WxTelemetry {
    pub fn push_log(&self, line: impl AsRef<str>) {
        let clean = sanitize_wx_log(line.as_ref());
        let mut guard = self
            .logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() >= MAX_LOG_ENTRIES {
            guard.pop_front();
        }
        guard.push_back(clean);
    }

    pub fn record_error(&self, err: impl AsRef<str>) {
        let clean = sanitize_wx_log(err.as_ref());
        *self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(clean.clone());
        self.push_log(format!("[ERR] {clean}"));
    }

    pub fn clear_error(&self) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn recent_logs(&self) -> Vec<String> {
        self.logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn update_meta(&self, meta: RuntimeMetaSnapshot) {
        *self
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = meta;
    }

    pub fn meta_snapshot(&self) -> RuntimeMetaSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// 将单条解密解码后的消息写入本地 `outbox`（幂等去重）。
pub async fn enqueue_decoded_message(
    outbox_pool: &SqlitePool,
    account: &str,
    shard: &str,
    msg: &DecodedWxMessage,
) -> anyhow::Result<bool> {
    let (key, payload) = build_ingest_payload(account, shard, msg);
    outbox::enqueue(outbox_pool, &key, &payload.to_string(), now_ms()).await
}

/// POST 单条 payload 到 `<server>/api/ingest`。
pub async fn post_ingest(
    client: &reqwest::Client,
    server: &str,
    collector_token: &str,
    bearer_token: Option<&str>,
    payload: &str,
) -> anyhow::Result<()> {
    let url = format!("{}/api/ingest", server.trim_end_matches('/'));
    let req = apply_wx_auth(
        client.post(&url).header("content-type", "application/json"),
        collector_token,
        bearer_token,
    );
    let resp = req.body(payload.to_string()).send().await?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        anyhow::bail!("服务端返回 HTTP {status}: {body}");
    }
    if body.get("ok").and_then(Value::as_bool) == Some(false) {
        anyhow::bail!("服务端拒绝入库: {body}");
    }
    Ok(())
}

/// 单轮 Outbox 转发：遇到首条失败即停，避免断网期间整队进死信。
pub async fn forward_once(
    outbox_pool: &SqlitePool,
    client: &reqwest::Client,
    server: &str,
    collector_token: &str,
    bearer_token: Option<&str>,
    telemetry: &WxTelemetry,
    batch_limit: i64,
) -> anyhow::Result<usize> {
    let now = now_ms();
    outbox::evict(outbox_pool, now).await?;
    let rows = outbox::due(outbox_pool, now, batch_limit).await?;
    let mut sent = 0usize;
    for row in rows {
        match post_ingest(
            client,
            server,
            collector_token,
            bearer_token,
            &row.payload_json,
        )
        .await
        {
            Ok(()) => {
                outbox::mark_sent(outbox_pool, &[row.id]).await?;
                telemetry.forwarded.fetch_add(1, Ordering::Relaxed);
                sent += 1;
            }
            Err(e) => {
                let outcome = outbox::mark_failed(outbox_pool, row.id, now).await?;
                telemetry.failed.fetch_add(1, Ordering::Relaxed);
                if outcome == outbox::FailedOutcome::Dead {
                    telemetry.record_error(format!("消息重传超过上限进死信 (id={}): {e}", row.id));
                } else {
                    telemetry.record_error(format!("上行 /api/ingest 失败，将自动退避重试: {e}"));
                }
                break;
            }
        }
    }
    if sent > 0 {
        telemetry.clear_error();
    }
    Ok(sent)
}

/// 发送一次心跳到 `POST /api/collector/heartbeat`。
pub async fn send_heartbeat_once(
    outbox_pool: &SqlitePool,
    client: &reqwest::Client,
    server: &str,
    collector_token: &str,
    bearer_token: Option<&str>,
    telemetry: &WxTelemetry,
) -> anyhow::Result<()> {
    let s = outbox::stats(outbox_pool).await.unwrap_or_default();
    let meta = telemetry.meta_snapshot();
    let status = if s.dead > 0 || !meta.capabilities.key_found {
        "degraded"
    } else {
        "online"
    };
    let body = json!({
        "name": HEARTBEAT_NAME,
        "platform": "wechat",
        "version": flash_hub_core::VERSION,
        "status": status,
        "meta": {
            "account": meta.account,
            "wechat_version": meta.wechat_version,
            "key_source": if meta.key_source.is_empty() { "none" } else { &meta.key_source },
            "capabilities": meta.capabilities,
            "decrypted_dbs": telemetry.decrypted_dbs.load(Ordering::Relaxed),
            "pending": s.pending,
            "dead": s.dead,
            "forwarded": telemetry.forwarded.load(Ordering::Relaxed),
            "failed": telemetry.failed.load(Ordering::Relaxed),
        }
    });

    let url = format!("{}/api/collector/heartbeat", server.trim_end_matches('/'));
    let resp = apply_wx_auth(client.post(&url), collector_token, bearer_token)
        .json(&body)
        .send()
        .await?;

    if resp.status().is_success() {
        telemetry
            .last_heartbeat_at
            .store(now_ms(), Ordering::Relaxed);
        return Ok(());
    }
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        telemetry.push_log("服务端尚未开启 /api/collector/heartbeat (HTTP 404)");
        return Ok(());
    }
    anyhow::bail!("心跳返回 HTTP {}", resp.status())
}

/// 后台 Outbox 转发循环。
pub async fn run_forwarder_loop(
    outbox_pool: SqlitePool,
    cfg: Arc<WxCollectorConfig>,
    telemetry: Arc<WxTelemetry>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let client = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .unwrap_or_default();
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        if let Err(e) = forward_once(
            &outbox_pool,
            &client,
            &cfg.server,
            &cfg.collector_token,
            cfg.bearer_token.as_deref(),
            &telemetry,
            20,
        )
        .await
        {
            telemetry.record_error(format!("Outbox 轮询失败: {e}"));
        }
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown_rx.changed() => break,
        }
    }
}

/// 后台 30 秒心跳上报循环。
pub async fn run_heartbeat_loop(
    outbox_pool: SqlitePool,
    cfg: Arc<WxCollectorConfig>,
    telemetry: Arc<WxTelemetry>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    if cfg.collector_token.trim().is_empty()
        && cfg
            .bearer_token
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    {
        return;
    }
    let client = reqwest::Client::builder()
        .timeout(HEARTBEAT_TIMEOUT)
        .build()
        .unwrap_or_default();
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
        if let Err(e) = send_heartbeat_once(
            &outbox_pool,
            &client,
            &cfg.server,
            &cfg.collector_token,
            cfg.bearer_token.as_deref(),
            &telemetry,
        )
        .await
        {
            telemetry.record_error(format!("心跳上报失败: {e}"));
        }
    }
}
