use axum::{extract::State, routing::get, Json, Router};
use im_hub_core::{store, Config};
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

    let bind = cfg.server.bind.clone();
    let db_path = cfg.server.data_dir.join("hub.sqlite");
    let pool = store::open(&db_path).await?;
    store::migrate(&pool).await?;
    tracing::info!(db = %db_path.display(), "数据库就绪");

    let state = AppState {
        pool,
        started_at: std::time::Instant::now(),
        cfg: Arc::new(cfg),
    };

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/status", get(status))
        .with_state(state);

    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "HTTP 监听中");
    axum::serve(listener, app).await?;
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
        "origin": s.cfg.owner.qq.is_empty(),
    }))
}

async fn status(State(s): State<AppState>) -> Json<Value> {
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM messages),
                (SELECT COUNT(*) FROM important),
                (SELECT COUNT(*) FROM pushes WHERE status='pending')",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap_or((0, 0, 0));

    Json(json!({
        "ok": true,
        "version": im_hub_core::VERSION,
        "messages": counts.0,
        "important": counts.1,
        "pending_push": counts.2,
        "onebot": {"small": "unknown", "big": "unknown"},
        "collectors": [],
    }))
}
