//! 微信增量出站通道：复用 `flash_hub_core::outbox` 断网队列，转发 `POST /api/ingest` 与 30s 心跳上报。

use std::collections::VecDeque;
use std::error::Error as StdError;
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
const EVICT_INTERVAL: Duration = Duration::from_secs(60);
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
    sanitize_wx_log(&raw)
}

/// 遍历完整 `std::error::Error::source()` 错误链，翻译常见 TLS/网络故障并脱敏输出。
pub fn format_http_error(err: &reqwest::Error) -> String {
    let parts = collect_error_chain(err);
    classify_http_error_chain(err.is_timeout(), err.is_connect(), &parts)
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

/// 将一批解密解码后的消息在单事务内写入本地 `outbox`（幂等去重）。
pub async fn enqueue_decoded_batch(
    outbox_pool: &SqlitePool,
    account: &str,
    shard: &str,
    msgs: &[DecodedWxMessage],
) -> anyhow::Result<u64> {
    if msgs.is_empty() {
        return Ok(0);
    }
    let items: Vec<(String, String)> = msgs
        .iter()
        .map(|msg| {
            let (key, payload) = build_ingest_payload(account, shard, msg);
            (key, payload.to_string())
        })
        .collect();
    outbox::enqueue_batch(outbox_pool, &items, now_ms()).await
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
    let resp = req
        .body(payload.to_string())
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("{}", format_http_error(&e)))?;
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
    forward_once_inner(
        outbox_pool,
        client,
        server,
        collector_token,
        bearer_token,
        telemetry,
        batch_limit,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn forward_once_inner(
    outbox_pool: &SqlitePool,
    client: &reqwest::Client,
    server: &str,
    collector_token: &str,
    bearer_token: Option<&str>,
    telemetry: &WxTelemetry,
    batch_limit: i64,
    run_evict: bool,
) -> anyhow::Result<usize> {
    let now = now_ms();
    if run_evict {
        outbox::evict(outbox_pool, now).await?;
    }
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
        .await
        .map_err(|e| anyhow::anyhow!("{}", format_http_error(&e)))?;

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
    let mut last_evict: Option<tokio::time::Instant> = None;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let should_evict = last_evict
            .map(|t| t.elapsed() >= EVICT_INTERVAL)
            .unwrap_or(true);
        let res = tokio::select! {
            biased;
            _ = shutdown_rx.changed() => break,
            res = forward_once_inner(
                &outbox_pool,
                &client,
                &cfg.server,
                &cfg.collector_token,
                cfg.bearer_token.as_deref(),
                &telemetry,
                20,
                should_evict,
            ) => res,
        };
        if should_evict {
            last_evict = Some(tokio::time::Instant::now());
        }
        if let Err(e) = res {
            telemetry.record_error(format!("Outbox 轮询失败: {e}"));
        }
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => break,
            _ = ticker.tick() => {}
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
            biased;
            _ = shutdown_rx.changed() => break,
            _ = ticker.tick() => {}
        }
        if *shutdown_rx.borrow() {
            break;
        }
        let res = tokio::select! {
            biased;
            _ = shutdown_rx.changed() => break,
            res = send_heartbeat_once(
                &outbox_pool,
                &client,
                &cfg.server,
                &cfg.collector_token,
                cfg.bearer_token.as_deref(),
                &telemetry,
            ) => res,
        };
        if let Err(e) = res {
            telemetry.record_error(format!("心跳上报失败: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_http_error_chain_translates_common_reasons_and_redacts_secrets() {
        let reset = classify_http_error_chain(
            false,
            true,
            &[
                "error sending request for url (https://hub.example.org/api/ingest)".into(),
                "connection error: An existing connection was forcibly closed by the remote host. (os error 10054)".into(),
            ],
        );
        assert!(reset.contains("TLS 握手被远端或中间网络重置"));

        let eof = classify_http_error_chain(
            false,
            false,
            &["error sending request".into(), "TLS handshake eof".into()],
        );
        assert!(eof.contains("TLS 握手被远端或中间网络重置"));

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

        let cert = classify_http_error_chain(
            false,
            true,
            &["invalid peer certificate: UnknownIssuer".into()],
        );
        assert!(cert.contains("TLS 证书校验失败"));

        let x509_err =
            classify_http_error_chain(false, true, &["x509: failed to parse trust anchor".into()]);
        assert!(x509_err.contains("TLS 证书校验失败"));

        let non_cert_substr = classify_http_error_chain(
            false,
            false,
            &["error sending request for url (https://concert.example.org/uncertain)".into()],
        );
        assert!(!non_cert_substr.contains("TLS 证书校验失败"));
        assert!(non_cert_substr.contains("请求服务端失败"));

        let dns = classify_http_error_chain(
            false,
            true,
            &["failed to lookup address information: No such host".into()],
        );
        assert!(dns.contains("域名解析失败"));

        let refused = classify_http_error_chain(
            false,
            true,
            &["tcp connect error: Connection refused (os error 10061)".into()],
        );
        assert!(refused.contains("连接被拒绝"));

        let timeout = classify_http_error_chain(true, false, &["operation timed out".into()]);
        assert!(timeout.contains("连接超时"));

        let fallback = classify_http_error_chain(
            false,
            false,
            &[
                "request failed".into(),
                "Bearer super-secret-jwt-999 collector_token=tok123".into(),
            ],
        );
        assert!(fallback.contains("请求服务端失败"));
        assert!(!fallback.contains("super-secret-jwt-999"));
        assert!(!fallback.contains("tok123"));
    }

    #[tokio::test]
    async fn format_http_error_translates_real_reqwest_connect_refused() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = listener.local_addr().unwrap();
        drop(listener);

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let err = client
            .post(format!("http://{closed_addr}/api/ingest"))
            .body("{}")
            .send()
            .await
            .unwrap_err();
        let msg = format_http_error(&err);
        assert!(
            msg.contains("连接被拒绝") || msg.contains("无法连接到服务器"),
            "unexpected formatted error: {msg}"
        );
        assert!(!msg.contains("error sending request for url"));
    }
}
