//! 采集端通用 OneBot v11 中继进程：本地反向/正向 WS 入口 + 本地队列 + 转发循环 + 上游 WS 桥接。
//!
//! 三个工作模式：
//! - `receive_only`：事件 → outbox → `/api/ingest`，绝不连上游发送 WS，拦截一切下行动作；
//! - `bidirectional`：事件 → outbox → `/api/ingest`，同时维护上游 WS（下行动作 + 回执 + 可选上行消息透传）；
//! - `send_only`：不写 outbox、不打 `/api/ingest`，仅维护上游 WS 与可选上行消息透传。

use flash_hub_relay::{RelayConfig, start_relay};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,flash_hub_relay=debug".into()),
        )
        .init();

    let path = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("FLASHHUB_RELAY_CONFIG").ok())
        .unwrap_or_else(|| "relay.toml".to_string());
    let cfg = RelayConfig::load(std::path::Path::new(&path))?;
    let handle = start_relay(cfg).await?;

    tokio::signal::ctrl_c().await?;
    handle.stop().await;
    Ok(())
}
