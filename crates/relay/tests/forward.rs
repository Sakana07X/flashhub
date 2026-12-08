//! 转发链路的端到端验证：入队 → 服务端可达时清零；服务端不可达时留队，恢复后补齐；
//! 以及通用 OneBot v11 双传输（反向/正向 WS）、access_token 鉴权、三模式硬边界与上行透传。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use flash_hub_core::outbox;
use flash_hub_relay::{
    RelayConfig, RelayMode, RelayStats, RelayTransport, forward_once, now_ms, post_one, start_relay,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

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
    let dir = fresh_dir(tag);
    let pool = flash_hub_core::store::open(&dir.join("r.sqlite"))
        .await
        .unwrap();
    outbox::init(&pool).await.unwrap();
    pool
}

fn fresh_dir(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "flashhub-relay-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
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
        ..Default::default()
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

fn sample_group_msg(msg_id: i64, text: &str) -> String {
    json!({
        "post_type": "message",
        "message_type": "group",
        "self_id": 10001,
        "group_id": 20002,
        "user_id": 30003,
        "message_id": msg_id,
        "time": 1_700_000_001,
        "message": [{"type": "text", "data": {"text": text}}],
        "raw_message": text,
        "sender": {"nickname": "测试号"}
    })
    .to_string()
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

#[tokio::test]
async fn receive_only_never_connects_upstream_and_blocks_downstream_sends() {
    let dir = fresh_dir("receive-only");
    let ingest_hits = Arc::new(AtomicUsize::new(0));
    let upstream_hits = Arc::new(AtomicUsize::new(0));

    #[derive(Clone)]
    struct MockState {
        ingest_hits: Arc<AtomicUsize>,
        upstream_hits: Arc<AtomicUsize>,
    }

    let app = Router::new()
        .route(
            "/api/ingest",
            post(
                |State(st): State<MockState>, Json(_): Json<Value>| async move {
                    st.ingest_hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/onebot/{account}",
            get(
                |State(st): State<MockState>, ws: WebSocketUpgrade| async move {
                    st.upstream_hits.fetch_add(1, Ordering::SeqCst);
                    ws.on_upgrade(|_sock| async {})
                },
            ),
        )
        .with_state(MockState {
            ingest_hits: ingest_hits.clone(),
            upstream_hits: upstream_hits.clone(),
        });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let db = dir.join("ro.sqlite");
    let mut c = cfg(format!("http://{srv_addr}"), db);
    c.mode = RelayMode::ReceiveOnly;
    c.upstream = Some(format!("ws://{srv_addr}/onebot/small"));
    c.use_for_push = true;
    c.bot_enabled = true;

    let handle = start_relay(c).await.unwrap();
    let ws_addr = handle.local_addr();

    let (mut client_ws, _) = tokio_tungstenite::connect_async(format!("ws://{ws_addr}/"))
        .await
        .expect("reverse ws root path should connect");
    client_ws
        .send(WsMsg::Text(sample_group_msg(501, "只收测试").into()))
        .await
        .unwrap();

    // 尝试投递下行动作：必须被拦下，blocked_sends 递增且协议端收不到
    let delivered = handle
        .try_send_downstream(
            &json!({"action": "send_group_msg", "params": {"group_id": 1}}).to_string(),
        )
        .await;
    assert!(!delivered, "receive_only 绝不能放行下行发送帧");
    assert_eq!(handle.blocked_sends(), 1);

    // 等转发轮次完成
    for _ in 0..30 {
        if ingest_hits.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert_eq!(ingest_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        upstream_hits.load(Ordering::SeqCst),
        0,
        "receive_only 绝不可连上游 WS"
    );
    assert!(!handle.upstream_connected());
    assert!(handle.client_connected());
    assert_eq!(handle.self_id().as_deref(), Some("10001"));

    // 协议端不应收到任何下行动作帧
    let maybe_down = tokio::time::timeout(Duration::from_millis(150), client_ws.next()).await;
    assert!(maybe_down.is_err(), "协议端不应收到任何下行动作帧");

    let logs = handle.recent_logs().join("\n");
    assert!(logs.contains("receive_only"), "审计日志应记录拦截: {logs}");

    let _ = client_ws.close(None).await;
    handle.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn send_only_skips_outbox_and_forwards_bot_events_and_actions() {
    let dir = fresh_dir("send-only");
    let ingest_hits = Arc::new(AtomicUsize::new(0));
    let captured_headers: Arc<Mutex<HashMap<String, String>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let captured_up_msgs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));

    let send_trigger = Arc::new(tokio::sync::Notify::new());

    #[derive(Clone)]
    struct MockState {
        ingest_hits: Arc<AtomicUsize>,
        captured_headers: Arc<Mutex<HashMap<String, String>>>,
        captured_up_msgs: Arc<Mutex<Vec<Value>>>,
        send_trigger: Arc<tokio::sync::Notify>,
    }

    let app = Router::new()
        .route(
            "/api/ingest",
            post(
                |State(st): State<MockState>, Json(_): Json<Value>| async move {
                    st.ingest_hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/onebot/{account}",
            get(
                |State(st): State<MockState>, headers: HeaderMap, ws: WebSocketUpgrade| async move {
                    let mut map = HashMap::new();
                    for (k, v) in &headers {
                        if let Ok(vs) = v.to_str() {
                            map.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                        }
                    }
                    *st.captured_headers.lock().await = map;
                    ws.on_upgrade(move |mut sock| async move {
                        let st_clone = st.clone();
                        st_clone.send_trigger.notified().await;
                        // 下发一条动作到 relay
                        let _ = sock
                            .send(AxumWsMsg::Text(
                                json!({"action": "send_private_msg", "echo": "e1"})
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        while let Some(Ok(AxumWsMsg::Text(t))) = sock.next().await {
                            if let Ok(v) = serde_json::from_str::<Value>(&t) {
                                st.captured_up_msgs.lock().await.push(v);
                            }
                        }
                    })
                },
            ),
        )
        .with_state(MockState {
            ingest_hits: ingest_hits.clone(),
            captured_headers: captured_headers.clone(),
            captured_up_msgs: captured_up_msgs.clone(),
            send_trigger: send_trigger.clone(),
        });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let db = dir.join("so.sqlite");
    let mut c = cfg(format!("http://{srv_addr}"), db.clone());
    c.mode = RelayMode::SendOnly;
    c.use_for_push = true;
    c.bot_enabled = true;

    let handle = start_relay(c).await.unwrap();
    let ws_addr = handle.local_addr();

    for _ in 0..20 {
        if handle.upstream_connected() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(handle.upstream_connected());

    let (mut client_ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{ws_addr}/onebot/small"))
            .await
            .unwrap();
    for _ in 0..20 {
        if handle.client_connected() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    send_trigger.notify_one();

    // 收到服务端下行动作帧并回传 echo
    let action_frame = tokio::time::timeout(Duration::from_secs(2), client_ws.next())
        .await
        .expect("should receive action frame")
        .unwrap()
        .unwrap();
    let action_val: Value = serde_json::from_str(action_frame.to_text().unwrap()).unwrap();
    assert_eq!(action_val["action"], "send_private_msg");

    client_ws
        .send(WsMsg::Text(
            json!({"status": "ok", "retcode": 0, "echo": "e1"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();

    // 发送消息事件：send_only 应透传至上游 WS（bot_enabled=true），绝不写入 outbox 或 POST /api/ingest
    client_ws
        .send(WsMsg::Text(sample_group_msg(601, "机器人你好").into()))
        .await
        .unwrap();

    for _ in 0..20 {
        if captured_up_msgs.lock().await.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let hdrs = captured_headers.lock().await.clone();
    assert_eq!(
        hdrs.get("x-collector-token").map(String::as_str),
        Some("test-token")
    );
    assert_eq!(
        hdrs.get("x-onebot-mode").map(String::as_str),
        Some("send_only")
    );
    assert_eq!(hdrs.get("x-onebot-push").map(String::as_str), Some("1"));
    assert_eq!(hdrs.get("x-onebot-bot").map(String::as_str), Some("1"));
    assert!(!hdrs.contains_key("x-onebot-relay-ingested"));

    let up = captured_up_msgs.lock().await.clone();
    assert!(
        up.iter()
            .any(|v| v.get("echo").and_then(Value::as_str) == Some("e1"))
    );
    assert!(
        up.iter()
            .any(|v| v.get("raw_message").and_then(Value::as_str) == Some("机器人你好"))
    );

    // 验证 outbox 为空且 /api/ingest 未收到请求
    assert_eq!(handle.health().await.pending, 0);
    assert_eq!(ingest_hits.load(Ordering::SeqCst), 0);

    let _ = client_ws.close(None).await;
    handle.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn reverse_ws_enforces_access_token_auth() {
    let dir = fresh_dir("auth-ws");
    let mut c = cfg("http://127.0.0.1:9".into(), dir.join("auth.sqlite"));
    c.mode = RelayMode::ReceiveOnly;
    c.access_token = Some("secret-onebot-tok".into());

    let handle = start_relay(c).await.unwrap();
    let addr = handle.local_addr();

    // 1. 无 token → 401
    let resp = reqwest::get(format!("http://{addr}/onebot/small"))
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 2. 错误 token → 401
    let resp_bad = reqwest::get(format!("http://{addr}/?access_token=wrong"))
        .await
        .unwrap();
    assert_eq!(resp_bad.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 3. 正确 query access_token → 握手成功
    let (mut ws_q, _) =
        tokio_tungstenite::connect_async(format!("ws://{addr}/?access_token=secret-onebot-tok"))
            .await
            .expect("query access_token should pass");
    let _ = ws_q.close(None).await;

    // 4. 正确 Bearer Header → 握手成功
    let mut req = format!("ws://{addr}/onebot/small")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_static("Bearer secret-onebot-tok"),
    );
    let (mut ws_h, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("bearer access_token should pass");
    let _ = ws_h.close(None).await;

    let logs = handle.recent_logs().join("\n");
    assert!(!logs.contains("secret-onebot-tok"));

    handle.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn forward_ws_connects_to_mock_client_and_bidirectional_sends_ingested_header() {
    let dir = fresh_dir("forward-ws");
    let ingest_hits = Arc::new(AtomicUsize::new(0));
    let up_headers: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let up_events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let mock_client_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    #[derive(Clone)]
    struct MockState {
        ingest_hits: Arc<AtomicUsize>,
        up_headers: Arc<Mutex<HashMap<String, String>>>,
        up_events: Arc<Mutex<Vec<Value>>>,
        mock_client_auth: Arc<Mutex<Option<String>>>,
    }

    let app = Router::new()
        .route(
            "/api/ingest",
            post(
                |State(st): State<MockState>, Json(_): Json<Value>| async move {
                    st.ingest_hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/onebot/{account}",
            get(
                |State(st): State<MockState>, headers: HeaderMap, ws: WebSocketUpgrade| async move {
                    let mut map = HashMap::new();
                    for (k, v) in &headers {
                        if let Ok(vs) = v.to_str() {
                            map.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                        }
                    }
                    *st.up_headers.lock().await = map;
                    ws.on_upgrade(move |mut sock| async move {
                        while let Some(Ok(AxumWsMsg::Text(t))) = sock.next().await {
                            if let Ok(v) = serde_json::from_str::<Value>(&t) {
                                st.up_events.lock().await.push(v);
                            }
                        }
                    })
                },
            ),
        )
        .route(
            "/mock-protocol",
            get(
                |State(st): State<MockState>, headers: HeaderMap, ws: WebSocketUpgrade| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    *st.mock_client_auth.lock().await = auth;
                    ws.on_upgrade(|mut sock| async move {
                        let _ = sock
                            .send(AxumWsMsg::Text(sample_group_msg(701, "正向WS消息").into()))
                            .await;
                        while let Some(Ok(_)) = sock.next().await {}
                    })
                },
            ),
        )
        .with_state(MockState {
            ingest_hits: ingest_hits.clone(),
            up_headers: up_headers.clone(),
            up_events: up_events.clone(),
            mock_client_auth: mock_client_auth.clone(),
        });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let c = RelayConfig {
        listen: "127.0.0.1:0".into(),
        db: dir.join("fw.sqlite"),
        server: format!("http://{srv_addr}"),
        token: Some("test-token".into()),
        bearer_token: None,
        account: "bot1".into(),
        batch: 20,
        poll_secs: 1,
        upstream: None, // 自动按 server 推导 ws://.../onebot/bot1
        heartbeat_name: None,
        mode: RelayMode::Bidirectional,
        transport: RelayTransport::ForwardWs,
        forward_url: Some(format!("ws://{srv_addr}/mock-protocol")),
        access_token: Some("fw-tok-99".into()),
        use_for_push: true,
        bot_enabled: true,
    };

    let handle = start_relay(c).await.unwrap();

    for _ in 0..30 {
        if ingest_hits.load(Ordering::SeqCst) >= 1 && !up_events.lock().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert_eq!(
        mock_client_auth.lock().await.as_deref(),
        Some("Bearer fw-tok-99")
    );
    assert_eq!(ingest_hits.load(Ordering::SeqCst), 1);
    assert!(handle.client_connected());
    assert!(handle.upstream_connected());
    assert_eq!(handle.self_id().as_deref(), Some("10001"));

    let hdrs = up_headers.lock().await.clone();
    assert_eq!(
        hdrs.get("x-onebot-mode").map(String::as_str),
        Some("bidirectional")
    );
    assert_eq!(hdrs.get("x-onebot-push").map(String::as_str), Some("1"));
    assert_eq!(hdrs.get("x-onebot-bot").map(String::as_str), Some("1"));
    assert_eq!(
        hdrs.get("x-onebot-relay-ingested").map(String::as_str),
        Some("1")
    );

    let ups = up_events.lock().await.clone();
    assert!(
        ups.iter()
            .any(|v| v.get("raw_message").and_then(Value::as_str) == Some("正向WS消息"))
    );

    handle.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn two_concurrent_forward_ws_instances_do_not_conflict() {
    let dir = fresh_dir("two-forward-ws");
    let ingest_hits = Arc::new(AtomicUsize::new(0));

    let msg_with_self = |self_id: i64, msg_id: i64, text: &str| {
        json!({
            "post_type": "message",
            "message_type": "group",
            "self_id": self_id,
            "group_id": 20002,
            "user_id": 30003,
            "message_id": msg_id,
            "time": 1_700_000_001,
            "message": [{"type": "text", "data": {"text": text}}],
            "raw_message": text,
            "sender": {"nickname": "测试号"}
        })
        .to_string()
    };

    let m1 = msg_with_self(20001, 801, "实例A事件");
    let m2 = msg_with_self(20002, 802, "实例B事件");

    let app = Router::new()
        .route(
            "/api/ingest",
            post(
                |State(hits): State<Arc<AtomicUsize>>, Json(_): Json<Value>| async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/mock-a",
            get(move |ws: WebSocketUpgrade| {
                let payload = m1.clone();
                async move {
                    ws.on_upgrade(move |mut sock| async move {
                        let _ = sock.send(AxumWsMsg::Text(payload.into())).await;
                        while let Some(Ok(_)) = sock.next().await {}
                    })
                }
            }),
        )
        .route(
            "/mock-b",
            get(move |ws: WebSocketUpgrade| {
                let payload = m2.clone();
                async move {
                    ws.on_upgrade(move |mut sock| async move {
                        let _ = sock.send(AxumWsMsg::Text(payload.into())).await;
                        while let Some(Ok(_)) = sock.next().await {}
                    })
                }
            }),
        )
        .with_state(ingest_hits.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg_a = RelayConfig {
        listen: String::new(),
        db: dir.join("fw-a.sqlite"),
        server: format!("http://{srv_addr}"),
        token: Some("test-token".into()),
        account: "fw-a".into(),
        batch: 20,
        poll_secs: 1,
        mode: RelayMode::ReceiveOnly,
        transport: RelayTransport::ForwardWs,
        forward_url: Some(format!("ws://{srv_addr}/mock-a")),
        ..Default::default()
    };
    let cfg_b = RelayConfig {
        listen: "none".into(),
        db: dir.join("fw-b.sqlite"),
        server: format!("http://{srv_addr}"),
        token: Some("test-token".into()),
        account: "fw-b".into(),
        batch: 20,
        poll_secs: 1,
        mode: RelayMode::ReceiveOnly,
        transport: RelayTransport::ForwardWs,
        forward_url: Some(format!("ws://{srv_addr}/mock-b")),
        ..Default::default()
    };

    let (res_a, res_b) = tokio::join!(start_relay(cfg_a), start_relay(cfg_b));
    let handle_a = res_a.expect("forward_ws instance A should start");
    let handle_b = res_b.expect("forward_ws instance B should start");

    assert!(handle_a.bound_addr().is_none());
    assert!(handle_b.bound_addr().is_none());

    for _ in 0..30 {
        if ingest_hits.load(Ordering::SeqCst) >= 2
            && handle_a.client_connected()
            && handle_b.client_connected()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert!(handle_a.client_connected());
    assert!(handle_b.client_connected());
    assert_eq!(handle_a.self_id().as_deref(), Some("20001"));
    assert_eq!(handle_b.self_id().as_deref(), Some("20002"));
    assert_eq!(ingest_hits.load(Ordering::SeqCst), 2);

    tokio::join!(handle_a.stop(), handle_b.stop());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn forward_ws_normalizes_rootless_url_and_forwards_bidirectionally() {
    use tokio_tungstenite::tungstenite::handshake::server::{
        ErrorResponse, Request as ServerReq, Response as ServerResp,
    };

    let dir = fresh_dir("forward-ws-rootless");
    let ingest_hits = Arc::new(AtomicUsize::new(0));
    let up_msgs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_uri: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let received_action: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));

    // 1. 直接使用 tokio_tungstenite::accept_hdr_async 的原生回环服务端
    let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    let captured_uri_srv = captured_uri.clone();
    let received_action_srv = received_action.clone();
    let action_sent_notify = Arc::new(tokio::sync::Notify::new());
    let action_sent_srv = action_sent_notify.clone();

    let ws_task = tokio::spawn(async move {
        let Ok((stream, _)) = ws_listener.accept().await else {
            return;
        };
        let uri_slot = captured_uri_srv.clone();
        let ws = tokio_tungstenite::accept_hdr_async(
            stream,
            move |req: &ServerReq, resp: ServerResp| -> Result<ServerResp, ErrorResponse> {
                let pq = req
                    .uri()
                    .path_and_query()
                    .map(|v| v.as_str().to_string())
                    .unwrap_or_default();
                if let Ok(mut guard) = uri_slot.try_lock() {
                    *guard = Some(pq.clone());
                }
                let authorized = pq.starts_with('/') && pq == "/?access_token=secret_tok";
                if !authorized {
                    let err_resp = tokio_tungstenite::tungstenite::http::Response::builder()
                        .status(401)
                        .body(Some("unauthorized".to_string()))
                        .unwrap();
                    return Err(err_resp);
                }
                Ok(resp)
            },
        )
        .await
        .expect("accept_hdr_async should succeed");

        let (mut sink, mut stream) = ws.split();
        sink.send(WsMsg::Text(sample_group_msg(901, "无路径WS上行").into()))
            .await
            .unwrap();
        action_sent_srv.notify_one();

        while let Some(Ok(msg)) = stream.next().await {
            if let WsMsg::Text(t) = msg
                && let Ok(v) = serde_json::from_str::<Value>(&t)
            {
                *received_action_srv.lock().await = Some(v.clone());
                if let Some(echo) = v.get("echo").cloned() {
                    let _ = sink
                        .send(WsMsg::Text(
                            json!({"status": "ok", "retcode": 0, "echo": echo})
                                .to_string()
                                .into(),
                        ))
                        .await;
                }
            }
        }
    });

    // 2. Mock FlashHub 服务端（/api/ingest + /onebot/{account}）
    #[derive(Clone)]
    struct MockHub {
        ingest_hits: Arc<AtomicUsize>,
        up_msgs: Arc<Mutex<Vec<Value>>>,
        action_trigger: Arc<tokio::sync::Notify>,
    }
    let app = Router::new()
        .route(
            "/api/ingest",
            post(
                |State(st): State<MockHub>, Json(_): Json<Value>| async move {
                    st.ingest_hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/onebot/{account}",
            get(
                |State(st): State<MockHub>, ws: WebSocketUpgrade| async move {
                    ws.on_upgrade(move |mut sock| async move {
                        st.action_trigger.notified().await;
                        let _ = sock
                            .send(AxumWsMsg::Text(
                                json!({"action": "send_group_msg", "echo": "echo-rootless-1"})
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        while let Some(Ok(AxumWsMsg::Text(t))) = sock.next().await {
                            if let Ok(v) = serde_json::from_str::<Value>(&t) {
                                st.up_msgs.lock().await.push(v);
                            }
                        }
                    })
                },
            ),
        )
        .with_state(MockHub {
            ingest_hits: ingest_hits.clone(),
            up_msgs: up_msgs.clone(),
            action_trigger: action_sent_notify.clone(),
        });

    let srv_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = srv_listener.local_addr().unwrap();
    let srv_task = tokio::spawn(async move {
        let _ = axum::serve(srv_listener, app).await;
    });

    // 3. 配置无路径的 forward_url：ws://127.0.0.1:<port>?access_token=secret_tok
    let c = RelayConfig {
        listen: String::new(),
        db: dir.join("fw-rootless.sqlite"),
        server: format!("http://{srv_addr}"),
        token: Some("test-token".into()),
        bearer_token: None,
        account: "bot_rootless".into(),
        batch: 20,
        poll_secs: 1,
        upstream: None,
        heartbeat_name: None,
        mode: RelayMode::Bidirectional,
        transport: RelayTransport::ForwardWs,
        forward_url: Some(format!("ws://{ws_addr}?access_token=secret_tok")),
        access_token: None,
        use_for_push: true,
        bot_enabled: true,
    };

    let handle = start_relay(c).await.unwrap();

    for _ in 0..40 {
        let has_echo = up_msgs
            .lock()
            .await
            .iter()
            .any(|v| v.get("echo").and_then(Value::as_str) == Some("echo-rootless-1"));
        if ingest_hits.load(Ordering::SeqCst) >= 1 && has_echo {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    let got_uri = captured_uri.lock().await.clone();
    assert_eq!(got_uri.as_deref(), Some("/?access_token=secret_tok"));
    assert!(got_uri.unwrap().starts_with('/'));
    assert_eq!(ingest_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        received_action
            .lock()
            .await
            .as_ref()
            .and_then(|v| v.get("action"))
            .and_then(Value::as_str),
        Some("send_group_msg")
    );
    let ups = up_msgs.lock().await.clone();
    assert!(
        ups.iter()
            .any(|v| v.get("raw_message").and_then(Value::as_str) == Some("无路径WS上行"))
    );
    assert!(
        ups.iter()
            .any(|v| v.get("echo").and_then(Value::as_str) == Some("echo-rootless-1"))
    );

    handle.stop().await;
    ws_task.abort();
    srv_task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
