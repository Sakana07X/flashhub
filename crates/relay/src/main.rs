//! 采集端转存进程：本地 OneBot 反向 WS 入口 + 本地队列 + 转发循环。
//!
//! 两个方向：
//! - 事件：协议端 → 本进程 → outbox → 服务端 /api/ingest（断网也不丢）；
//! - 动作：服务端 → 上游反向 WS → 本进程 → 协议端（推送 / 问答仍然可用）。

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use flash_hub_core::onebot::event::Event;
use flash_hub_core::outbox;
use flash_hub_relay::{
    Health, RelayConfig, RelayStats, build_ingest, health, now_ms, run_forwarder,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::tungstenite::Message as WsMsg;

#[derive(Clone)]
struct AppState {
    cfg: Arc<RelayConfig>,
    pool: SqlitePool,
    stats: Arc<RelayStats>,
    /// 最近一次事件里的 self_id，供 action 回包使用。
    self_id: Arc<AtomicI64>,
    /// 当前本地连接的下行通道：上游动作帧写这里。
    local: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    /// 本地连接的回复帧写这里，由 bridge 转给上游。
    up_tx: mpsc::Sender<String>,
}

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
    let cfg = Arc::new(RelayConfig::load(std::path::Path::new(&path))?);
    let pool = flash_hub_core::store::open(&cfg.db).await?;
    outbox::init(&pool).await?;

    let stats = Arc::new(RelayStats::default());
    tokio::spawn(run_forwarder(pool.clone(), cfg.clone(), stats.clone()));

    let (up_tx, up_rx) = mpsc::channel::<String>(256);
    let local: Arc<Mutex<Option<mpsc::Sender<String>>>> = Arc::new(Mutex::new(None));
    if let Some(url) = cfg.upstream.clone() {
        tokio::spawn(bridge(url, local.clone(), up_rx));
    }

    let state = AppState {
        cfg: cfg.clone(),
        pool,
        stats,
        self_id: Arc::new(AtomicI64::new(0)),
        local,
        up_tx,
    };
    let app = Router::new()
        .route("/onebot/{account}", get(onebot_ws))
        .route("/healthz", get(healthz))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&cfg.listen)
        .await
        .map_err(|e| anyhow::anyhow!("监听 {} 失败: {e}", cfg.listen))?;
    tracing::info!(
        listen = %cfg.listen,
        server = %cfg.server,
        db = %cfg.db.display(),
        account = %cfg.account,
        upstream = cfg.upstream.as_deref().unwrap_or("none"),
        "relay 已启动"
    );
    axum::serve(listener, app).await?;
    Ok(())
}

async fn healthz(State(st): State<AppState>) -> Json<Health> {
    Json(health(&st.pool, &st.cfg, &st.stats).await)
}

async fn onebot_ws(
    ws: WebSocketUpgrade,
    Path(account): Path<String>,
    State(st): State<AppState>,
) -> impl IntoResponse {
    if account != st.cfg.account {
        tracing::warn!(%account, want = %st.cfg.account, "账号路径不匹配，拒绝接入");
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    ws.on_upgrade(move |socket| handle_socket(socket, st))
        .into_response()
}

async fn handle_socket(mut socket: WebSocket, st: AppState) {
    tracing::info!(account = %st.cfg.account, "协议端已连接");
    let (down_tx, mut down_rx) = mpsc::channel::<String>(256);
    *st.local.lock().await = Some(down_tx);
    let mut accepted = 0u64;

    loop {
        tokio::select! {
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
                                Err(e) => tracing::warn!(%key, "入队失败: {e}"),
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
}

/// 维持到服务端 /onebot/{account} 的上游 WS：下行转发动作，上行回传回执。
async fn bridge(
    url: String,
    local: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    mut up_rx: mpsc::Receiver<String>,
) {
    loop {
        match tokio_tungstenite::connect_async(&url).await {
            Ok((ws, _)) => {
                tracing::info!(%url, "上游已连接");
                let (mut sink, mut stream) = ws.split();
                loop {
                    tokio::select! {
                        incoming = stream.next() => match incoming {
                            Some(Ok(WsMsg::Text(t))) => {
                                if let Some(tx) = local.lock().await.as_ref() {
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
                tracing::warn!(%url, "上游断开，准备重连");
            }
            Err(e) => tracing::warn!(%url, "上游连接失败: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}
