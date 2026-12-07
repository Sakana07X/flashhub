//! 转发链路的端到端验证：入队 → 服务端可达时清零；服务端不可达时留队，恢复后补齐。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use flash_hub_core::outbox;
use flash_hub_relay::{RelayConfig, RelayStats, forward_once, now_ms, post_one};
use serde_json::{Value, json};
use sqlx::SqlitePool;

async fn stub_server(hits: Arc<AtomicUsize>) -> String {
    let app = Router::new()
        .route(
            "/api/ingest",
            post(
                |State(hits): State<Arc<AtomicUsize>>, Json(_body): Json<Value>| async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"ok": true}))
                },
            ),
        )
        .with_state(hits);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn fresh_pool(tag: &str) -> SqlitePool {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "flashhub-relay-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let pool = flash_hub_core::store::open(&dir.join("r.sqlite"))
        .await
        .unwrap();
    outbox::init(&pool).await.unwrap();
    pool
}

fn cfg(server: String, db: std::path::PathBuf) -> RelayConfig {
    RelayConfig {
        listen: "127.0.0.1:0".into(),
        db,
        server,
        token: Some("test-token".into()),
        account: "small".into(),
        batch: 50,
        poll_secs: 1,
        upstream: None,
        heartbeat_name: None,
    }
}

async fn enqueue_n(pool: &SqlitePool, n: usize) {
    for i in 0..n {
        let key = format!("10000:group:20000:{i}");
        let payload = json!({
            "platform": "qq", "scope": "group", "external_id": "20000",
            "name": "甲", "messages": [{"message_id": i.to_string(), "sender_id": "30000",
            "sender_name": "甲", "text": format!("m{i}"), "ts": 1_700_000_000,
            "segments": [], "self_id": "10000"}]
        });
        outbox::enqueue(pool, &key, &payload.to_string(), now_ms())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn drains_queue_when_server_is_reachable() {
    let hits = Arc::new(AtomicUsize::new(0));
    let server = stub_server(hits.clone()).await;
    let pool = fresh_pool("ok").await;
    enqueue_n(&pool, 10).await;

    let client = reqwest::Client::new();
    let sent = forward_once(
        &pool,
        &client,
        &cfg(server, "unused".into()),
        &RelayStats::default(),
    )
    .await
    .unwrap();

    assert_eq!(sent, 10);
    assert_eq!(hits.load(Ordering::SeqCst), 10);
    assert_eq!(outbox::stats(&pool).await.unwrap().pending, 0);
}

#[tokio::test]
async fn keeps_queue_when_server_is_down_then_recovers() {
    let pool = fresh_pool("down").await;
    enqueue_n(&pool, 10).await;

    // 打向一个必然拒绝连接的端口：一条都不该丢
    let client = reqwest::Client::new();
    let mut offline = cfg("http://127.0.0.1:9".into(), "unused".into());
    offline.token = Some("test-token".into());
    let sent = forward_once(&pool, &client, &offline, &RelayStats::default())
        .await
        .unwrap();
    assert_eq!(sent, 0);
    assert_eq!(outbox::stats(&pool).await.unwrap().pending, 10);
    let attempts: i64 = sqlx::query_scalar("SELECT MAX(attempts) FROM pending_ingest")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(attempts, 1, "失败一次应记录 attempts=1");

    // 服务端恢复：把到期时间拉回现在，模拟退避时间已过
    sqlx::query("UPDATE pending_ingest SET next_at = 0")
        .execute(&pool)
        .await
        .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let server = stub_server(hits.clone()).await;
    let sent = forward_once(
        &pool,
        &client,
        &cfg(server, "unused".into()),
        &RelayStats::default(),
    )
    .await
    .unwrap();
    assert_eq!(sent, 10, "恢复后应补齐 10 条");
    assert_eq!(hits.load(Ordering::SeqCst), 10);
    assert_eq!(outbox::stats(&pool).await.unwrap().pending, 0);
}

#[tokio::test]
async fn duplicate_external_id_is_sent_once() {
    let hits = Arc::new(AtomicUsize::new(0));
    let server = stub_server(hits.clone()).await;
    let pool = fresh_pool("dup").await;
    enqueue_n(&pool, 1).await;
    enqueue_n(&pool, 1).await;

    let client = reqwest::Client::new();
    let sent = forward_once(
        &pool,
        &client,
        &cfg(server, "unused".into()),
        &RelayStats::default(),
    )
    .await
    .unwrap();
    assert_eq!(sent, 1);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn rejects_bad_token_from_server() {
    // 401 也必须算失败，不能误删本地队列
    let app = Router::new().route(
        "/api/ingest",
        post(|| async {
            (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(json!({"ok": false})),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let pool = fresh_pool("auth").await;
    enqueue_n(&pool, 1).await;
    let client = reqwest::Client::new();
    let cfg = cfg(format!("http://{addr}"), "unused".into());
    let err = post_one(&client, &cfg, "{}").await;
    assert!(err.is_err(), "401 应返回错误");
    assert_eq!(outbox::stats(&pool).await.unwrap().pending, 1);
}
