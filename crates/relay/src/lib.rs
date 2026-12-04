//! 采集端本地转存（Q5）：OneBot 事件先落 SQLite，再由后台任务转发到服务端 `/api/ingest`。
//!
//! 协议端（SnowLuma 等）把反向 WS 指向本进程；本进程只做三件事：
//! 1. 收事件，`normalize` 成与服务端同构的 ingest 请求，`outbox` 去重入队；
//! 2. 后台按退避阶梯重发，服务端恢复后自动补齐；
//! 3. 提供 `/healthz` 暴露队列深度。
//!
//! 这里不保存任何密钥；`token` 仅用于请求头。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use flash_hub_core::ingest::normalize;
use flash_hub_core::onebot::event::Event;
use flash_hub_core::outbox;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;

/// 运行配置，来自 TOML。
#[derive(Debug, Clone, Deserialize)]
pub struct RelayConfig {
    /// 监听地址，默认只绑本机。
    #[serde(default = "default_listen")]
    pub listen: String,
    /// 本地队列文件；相对路径以配置文件所在目录为准。
    pub db: PathBuf,
    /// 服务端根地址，例如 https://flashhub.example.com:18447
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
        if cfg.server.trim().is_empty() {
            anyhow::bail!("server 不能为空");
        }
        if cfg.batch <= 0 {
            anyhow::bail!("batch 必须为正数");
        }
        Ok(cfg)
    }
}

/// 累计计数，供 /healthz 展示。
#[derive(Debug, Default)]
pub struct RelayStats {
    pub forwarded: AtomicU64,
    pub failed: AtomicU64,
    pub dead: AtomicU64,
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
    if let Some(t) = cfg.token.as_deref() {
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
                break;
            }
            Err(e) => {
                let outcome = outbox::mark_failed(pool, row.id, now).await?;
                stats.failed.fetch_add(1, Ordering::Relaxed);
                if outcome == outbox::FailedOutcome::Dead {
                    stats.dead.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(id = row.id, "事件重试到上限，进死信: {e}");
                } else {
                    tracing::warn!(id = row.id, "转发失败，稍后重试: {e}");
                }
                break;
            }
        }
    }
    Ok(sent)
}

/// 常驻转发循环。
pub async fn run_forwarder(pool: SqlitePool, cfg: Arc<RelayConfig>, stats: Arc<RelayStats>) {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_default();
    let interval = std::time::Duration::from_secs(cfg.poll_secs.max(1));
    loop {
        if let Err(e) = forward_once(&pool, &client, &cfg, &stats).await {
            tracing::warn!("转发轮次失败: {e}");
        }
        tokio::time::sleep(interval).await;
    }
}

/// /healthz 输出。
#[derive(Debug, Serialize)]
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
}
