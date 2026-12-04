use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::response::Response;
use axum::routing::{get, patch};
use axum::{Json, Router};
use im_hub_core::ingest::{Ingest, IngestOutcome};
use im_hub_core::onebot::event::Event;
use im_hub_core::sources::{self, SourceStatus};
use im_hub_core::{store, Config};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone)]
struct AppState {
    pool: SqlitePool,
    started_at: std::time::Instant,
    cfg: Arc<Config>,
}

#[derive(Deserialize)]
struct SourcesQuery {
    status: Option<String>,
}

#[derive(Deserialize)]
struct SourcePatch {
    status: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cfg_path = parse_args()?;
    let cfg = Config::load(&cfg_path)?;
    tracing::info!(version = im_hub_core::VERSION, config = %cfg_path.display(), "im-hub-server 启动");

    let api_addr: SocketAddr = cfg.server.bind.parse()?;
    let ws_addr: SocketAddr = cfg.onebot.ws_bind.parse()?;
    let db_path = cfg.server.data_dir.join("hub.sqlite");
    let preload = cfg.filter.group_allow.clone();

    let pool = store::open(&db_path).await?;
    store::migrate(&pool).await?;
    if !preload.is_empty() {
        let n = sources::preload_enabled(&pool, "qq", &preload).await?;
        tracing::info!(count = n, "已预启用配置中的群");
    }
    tracing::info!(db = %db_path.display(), "数据库就绪");

    let state = AppState {
        pool,
        started_at: std::time::Instant::now(),
        cfg: Arc::new(cfg),
    };

    let api_app = Router::new()
        .route("/api/health", get(health))
        .route("/api/status", get(status))
        .route("/api/sources", get(list_sources))
        .route("/api/sources/{id}", patch(patch_source))
        .with_state(state.clone());

    let ws_app = Router::new()
        .route("/onebot/{account}", get(onebot_ws))
        .with_state(state);

    let api_listener = tokio::net::TcpListener::bind(api_addr).await?;
    let ws_listener = tokio::net::TcpListener::bind(ws_addr).await?;
    tracing::info!(api = %api_addr, ws = %ws_addr, "监听中");

    let ws_task = tokio::spawn(async move {
        if let Err(e) = axum::serve(ws_listener, ws_app).await {
            tracing::error!(error = %e, "OneBot WS 服务退出");
        }
    });

    axum::serve(api_listener, api_app).await?;
    ws_task.abort();
    Ok(())
}

fn parse_args() -> anyhow::Result<PathBuf> {
    let mut args = std::env::args().skip(1);
    let mut cfg = PathBuf::from("/etc/im-hub/config.toml");
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" => {
                if let Some(v) = args.next() {
                    cfg = PathBuf::from(v);
                }
            }
            "--help" | "-h" => {
                println!("用法: im-hub-server [--config <path>]");
                std::process::exit(0);
            }
            other => anyhow::bail!("未知参数: {other}"),
        }
    }
    Ok(cfg)
}

async fn health(State(s): State<AppState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "version": im_hub_core::VERSION,
        "uptime_s": s.started_at.elapsed().as_secs(),
        "owner_configured": !s.cfg.owner.qq.is_empty(),
    }))
}

async fn status(State(s): State<AppState>) -> Json<Value> {
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM messages),
                (SELECT COUNT(*) FROM important),
                (SELECT COUNT(*) FROM pushes WHERE status='pending'),
                (SELECT COUNT(*) FROM sources WHERE status='pending')",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap_or((0, 0, 0, 0));

    Json(json!({
        "ok": true,
        "version": im_hub_core::VERSION,
        "messages": counts.0,
        "important": counts.1,
        "pending_push": counts.2,
        "pending_sources": counts.3,
        "onebot": {"small": "unknown", "big": "unknown"},
        "collectors": [],
    }))
}

async fn list_sources(State(s): State<AppState>, Query(q): Query<SourcesQuery>) -> Json<Value> {
    let status = q.status.as_deref().and_then(SourceStatus::parse);
    match sources::list(&s.pool, status).await {
        Ok(items) => Json(json!({ "ok": true, "items": items })),
        Err(e) => {
            Json(json!({ "ok": false, "error": { "code": "INTERNAL", "message": e.to_string() } }))
        }
    }
}

async fn patch_source(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<SourcePatch>,
) -> Json<Value> {
    let Some(status) = SourceStatus::parse(&body.status) else {
        return Json(
            json!({ "ok": false, "error": { "code": "VALIDATION", "message": "status 非法" } }),
        );
    };
    match sources::set_status(&s.pool, id, status).await {
        Ok(true) => Json(json!({ "ok": true, "id": id, "status": status.as_str() })),
        Ok(false) => {
            Json(json!({ "ok": false, "error": { "code": "NOT_FOUND", "message": "来源不存在" } }))
        }
        Err(e) => {
            Json(json!({ "ok": false, "error": { "code": "INTERNAL", "message": e.to_string() } }))
        }
    }
}

async fn onebot_ws(
    ws: WebSocketUpgrade,
    Path(account): Path<String>,
    State(st): State<AppState>,
) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, account, st))
}

async fn handle_socket(mut socket: WebSocket, account: String, st: AppState) {
    let role = match account.as_str() {
        "small" => "interactive",
        "big" => "readonly",
        _ => {
            tracing::warn!(%account, "未知 OneBot 账号路径");
            let _ = socket.send(WsMessage::Close(None)).await;
            return;
        }
    };

    let ingest = Ingest::new(st.pool.clone(), st.cfg.owner.qq.clone());
    tracing::info!(%account, %role, "OneBot 实例已连接");

    while let Some(Ok(msg)) = socket.recv().await {
        match msg {
            WsMessage::Text(t) => {
                let text = t.as_str();
                match serde_json::from_str::<Event>(text) {
                    Ok(ev) => match ingest.handle(role, ev, text).await {
                        Ok(IngestOutcome::Stored(id)) => {
                            tracing::debug!(id, %account, "消息已入库")
                        }
                        Ok(IngestOutcome::PendingSource) => {
                            tracing::info!(%account, "发现新的消息源，等待确认");
                        }
                        Ok(other) => tracing::trace!(?other, "跳过的消息"),
                        Err(e) => tracing::warn!(error = %e, "入库失败"),
                    },
                    Err(e) => tracing::debug!(error = %e, "事件解析失败"),
                }
            }
            WsMessage::Ping(_) | WsMessage::Pong(_) => {}
            WsMessage::Close(_) => break,
            WsMessage::Binary(_) => {}
        }
    }

    tracing::info!(%account, "OneBot 实例断开");
}
