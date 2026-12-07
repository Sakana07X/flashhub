//! 采集端转存进程：本地 OneBot 反向 WS 入口 + 本地队列 + 转发循环。
//!
//! 两个方向：
//! - 事件：协议端 → 本进程 → outbox → 服务端 /api/ingest（断网也不丢）；
//! - 动作：服务端 → 上游反向 WS → 本进程 → 协议端（推送 / 问答仍然可用）。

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
