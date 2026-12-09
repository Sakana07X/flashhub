//! 采集端心跳与实时状态接口：/api/collector/heartbeat 与 /api/collectors。

use crate::api::now_ms;
use crate::state::AppState;
use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};

const ONLINE_WINDOW_MS: i64 = 90_000;
const MAX_META_BYTES: usize = 16384;

fn err_resp(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error": { "code": code, "message": message.into() } })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct HeartbeatReq {
    pub name: String,
    pub platform: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub meta: Option<Value>,
}

/// `POST /api/collector/heartbeat`（需 `x-collector-token`）：上报采集端存活心跳与元信息。
pub async fn heartbeat(State(st): State<AppState>, body: Bytes) -> Response {
    let req: HeartbeatReq = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "VALIDATION",
                "请求体 JSON 格式非法",
            );
        }
    };

    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "VALIDATION",
            "name 不能为空、不能包含控制字符且长度不超过 64 字符",
        );
    }

    let platform = req.platform.trim();
    if platform.is_empty()
        || platform.chars().count() > 32
        || platform.chars().any(char::is_control)
    {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "VALIDATION",
            "platform 不能为空、不能包含控制字符且长度不超过 32 字符",
        );
    }

    let status = req.status.as_deref().map(str::trim).unwrap_or("online");
    if !matches!(status, "online" | "degraded" | "offline") {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "VALIDATION",
            "status 仅支持 online / degraded / offline",
        );
    }

    let version = match req.version {
        Some(v) => {
            let trimmed = v.trim();
            if trimmed.chars().any(char::is_control) || trimmed.chars().count() > 32 {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "VALIDATION",
                    "version 不能包含控制字符且长度不超过 32 字符",
                );
            }
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        None => None,
    };

    let meta = match req.meta {
        Some(v) => {
            let encoded = match serde_json::to_string(&v) {
                Ok(s) => s,
                Err(_) => {
                    return err_resp(StatusCode::BAD_REQUEST, "VALIDATION", "meta 序列化失败");
                }
            };
            if encoded.len() > MAX_META_BYTES {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "VALIDATION",
                    "meta 序列化后不能超过 16384 字节",
                );
            }
            Some(encoded)
        }
        None => None,
    };

    let now = now_ms();
    match sqlx::query(
        "INSERT INTO collectors (name, platform, last_seen, version, status, meta)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(name) DO UPDATE SET
             platform = excluded.platform,
             last_seen = excluded.last_seen,
             version = excluded.version,
             status = excluded.status,
             meta = excluded.meta",
    )
    .bind(name)
    .bind(platform)
    .bind(now)
    .bind(version.as_deref())
    .bind(status)
    .bind(meta.as_deref())
    .execute(&st.pool)
    .await
    {
        Ok(_) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "name": name, "last_seen": now })),
        )
            .into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", e.to_string()),
    }
}

/// 查询采集端列表并按 90 秒心跳窗口计算在线态。
pub async fn list_collectors(pool: &SqlitePool, now_ms: i64) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, name, platform, version, status, last_seen, meta
         FROM collectors
         ORDER BY last_seen DESC, name ASC",
    )
    .fetch_all(pool)
    .await?;

    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        let id: i64 = r.try_get("id")?;
        let name: String = r.try_get("name")?;
        let platform: String = r.try_get("platform")?;
        let version: Option<String> = r.try_get("version")?;
        let status: String = r.try_get("status")?;
        let last_seen: i64 = r.try_get("last_seen")?;
        let meta_raw: Option<String> = r.try_get("meta")?;
        let online = status != "offline" && now_ms.saturating_sub(last_seen) <= ONLINE_WINDOW_MS;
        let meta = meta_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null);
        items.push(json!({
            "id": id,
            "name": name,
            "platform": platform,
            "version": version,
            "status": status,
            "online": online,
            "last_seen": last_seen,
            "meta": meta,
        }));
    }
    Ok(items)
}

/// `GET /api/collectors`（需面板/设备令牌）：返回已注册采集端及其在线状态。
pub async fn get_collectors(State(st): State<AppState>) -> Response {
    match list_collectors(&st.pool, now_ms()).await {
        Ok(items) => (StatusCode::OK, Json(json!({ "ok": true, "items": items }))).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotcfg;
    use crate::state::{AppState, PairRateLimiter, Stats};
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use flash_hub_core::aggregate::Aggregator;
    use flash_hub_core::config::{
        Config, FilterConfig, IngestConfig, LlmConfig, OneBotAccount, OneBotConfig, OwnerConfig,
        PushConfig, QaConfig, ServerConfig, VisionConfig,
    };
    use flash_hub_core::devices;
    use flash_hub_core::onebot::api::OneBotHttp;
    use flash_hub_core::onebot::ws_sink::{OneBotRegistry, Sender};
    use flash_hub_core::push::PushService;
    use flash_hub_core::store;
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::sync::{Mutex, RwLock};
    use tower::ServiceExt;

    const MASTER_TOKEN: &str = "collector-test-master-token";
    const COLLECTOR_TOKEN: &str = "collector-secret-token";

    async fn test_app(collector_token: Option<&str>) -> (Router, AppState) {
        let dir = std::env::temp_dir().join(format!(
            "flashhub-collector-{}",
            devices::generate_device_id()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pool = store::open(&dir.join("t.sqlite")).await.expect("open");
        store::migrate(&pool).await.expect("migrate");

        let cfg = Config {
            server: ServerConfig {
                bind: "127.0.0.1:0".into(),
                token: MASTER_TOKEN.into(),
                data_dir: dir.clone(),
                media_dir: dir.join("media"),
            },
            onebot: OneBotConfig {
                ws_bind: "127.0.0.1:0".into(),
                small: OneBotAccount {
                    ws_path: "/onebot/small".into(),
                    http: "http://127.0.0.1:1".into(),
                    access_token: None,
                    send: None,
                    role: "interactive".into(),
                },
                big: OneBotAccount {
                    ws_path: "/onebot/big".into(),
                    http: "http://127.0.0.1:1".into(),
                    access_token: None,
                    send: None,
                    role: "readonly".into(),
                },
            },
            owner: OwnerConfig { qq: "10001".into() },
            ingest: IngestConfig::default(),
            filter: FilterConfig::default(),
            llm: LlmConfig {
                base_url: String::new(),
                api_key_file: PathBuf::from("nonexistent"),
                text_model: String::new(),
                vision_model: None,
                timeout_ms: 1000,
            },
            vision: VisionConfig::default(),
            push: PushConfig::default(),
            qa: QaConfig::default(),
        };

        let hot = hotcfg::build(&cfg, &BTreeMap::new()).cfg;
        let onebot = OneBotRegistry::new();
        let onebot_http = OneBotHttp::new(&cfg.onebot.small.http, None).expect("onebot");
        let sender = Sender::Registry {
            registry: onebot.clone(),
            fallback_http: Some(onebot_http),
        };
        let pusher = PushService::new(
            pool.clone(),
            hot.push.clone(),
            hot.owner_qq.clone(),
            sender.clone(),
        );
        let updater = crate::update_api::ServerUpdateManager::from_config(&cfg, &hot);

        let state = AppState {
            pool,
            started_at: std::time::Instant::now(),
            cfg: Arc::new(cfg),
            rules: Arc::new(RwLock::new(Vec::new())),
            agg: Arc::new(Mutex::new(Aggregator::new(30_000))),
            stats: Arc::new(Mutex::new(Stats::default())),
            hot: Arc::new(RwLock::new(Arc::new(hot))),
            push: Arc::new(Mutex::new(pusher)),
            collector_token: collector_token.map(str::to_string),
            pair_limiter: PairRateLimiter::default(),
            onebot,
            updater,
            backfill_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };

        let router = crate::build_api_router(state.clone());
        (router, state)
    }

    async fn call_panel(
        app: &Router,
        method: Method,
        uri: &str,
        bearer: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(tok) = bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        let req = builder.body(Body::empty()).expect("req");
        let resp = app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let val: Value = serde_json::from_slice(&bytes).expect("json");
        (status, val)
    }

    async fn call_collector_raw(
        app: &Router,
        token: Option<&str>,
        body: &str,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/api/collector/heartbeat")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(tok) = token {
            builder = builder.header("x-collector-token", tok);
        }
        let req = builder.body(Body::from(body.to_string())).expect("req");
        let resp = app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let val: Value = serde_json::from_slice(&bytes).expect("json");
        (status, val)
    }

    #[tokio::test]
    async fn collector_heartbeat_auth_validation_and_online_status() {
        // 未配置 collector_token 时返回 503
        let (disabled_app, _) = test_app(None).await;
        let (s, v) = call_collector_raw(
            &disabled_app,
            Some(COLLECTOR_TOKEN),
            r#"{"name":"win-pc","platform":"wechat"}"#,
        )
        .await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(v["error"]["code"], "COLLECTOR_DISABLED");

        let (app, st) = test_app(Some(COLLECTOR_TOKEN)).await;

        // 缺少或错误 x-collector-token 返回 401
        let (s, v) =
            call_collector_raw(&app, None, r#"{"name":"win-pc","platform":"wechat"}"#).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");

        let (s, v) = call_collector_raw(
            &app,
            Some("wrong-token"),
            r#"{"name":"win-pc","platform":"wechat"}"#,
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");

        // 非法 JSON 与字段校验失败返回 400 VALIDATION
        for bad_body in [
            "{broken".to_string(),
            r#"{"name":"   ","platform":"wechat"}"#.to_string(),
            r#"{"name":"win\npc","platform":"wechat"}"#.to_string(),
            format!(r#"{{"name":"{}","platform":"wechat"}}"#, "a".repeat(65)),
            r#"{"name":"win-pc","platform":""}"#.to_string(),
            r#"{"name":"win-pc","platform":"wechat","status":"unknown"}"#.to_string(),
            format!(
                r#"{{"name":"win-pc","platform":"wechat","version":"{}"}}"#,
                "1".repeat(33)
            ),
            format!(
                r#"{{"name":"win-pc","platform":"wechat","meta":{{"blob":"{}"}}}}"#,
                "x".repeat(16385)
            ),
        ] {
            let (s, v) = call_collector_raw(&app, Some(COLLECTOR_TOKEN), &bad_body).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "应拒绝请求体: {bad_body}");
            assert_eq!(v["error"]["code"], "VALIDATION");
        }

        // 合法心跳写入并支持 UPSERT 更新
        let (s, hb1) = call_collector_raw(
            &app,
            Some(COLLECTOR_TOKEN),
            r#"{"name":"win-pc","platform":"wechat","version":"0.2.0","status":"online","meta":{"queue":2}}"#,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(hb1["ok"], true);
        assert_eq!(hb1["name"], "win-pc");
        assert!(hb1["last_seen"].as_i64().is_some());

        let (s, hb2) = call_collector_raw(
            &app,
            Some(COLLECTOR_TOKEN),
            r#"{"name":"win-pc","platform":"wechat","version":"0.2.1","status":"degraded","meta":{"queue":5,"lag_ms":120}}"#,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(hb2["name"], "win-pc");

        // GET /api/collectors 鉴权与字段校验
        let (s, _) = call_panel(&app, Method::GET, "/api/collectors", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);

        let (s, list) = call_panel(&app, Method::GET, "/api/collectors", Some(MASTER_TOKEN)).await;
        assert_eq!(s, StatusCode::OK);
        let items = list["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["name"], "win-pc");
        assert_eq!(items[0]["platform"], "wechat");
        assert_eq!(items[0]["version"], "0.2.1");
        assert_eq!(items[0]["status"], "degraded");
        assert_eq!(items[0]["online"], true);
        assert_eq!(items[0]["meta"]["queue"], 5);

        // GET /api/status 回填 collectors 且断言版本常量
        let (s, status) = call_panel(&app, Method::GET, "/api/status", Some(MASTER_TOKEN)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(status["version"], flash_hub_core::VERSION);
        assert_eq!(status["collectors"].as_array().unwrap().len(), 1);
        assert_eq!(status["collectors"][0]["online"], true);

        // 超过 90 秒未心跳自动判为 offline (online=false)
        let expired_seen = now_ms() - 95_000;
        sqlx::query("UPDATE collectors SET last_seen = ?1 WHERE name = 'win-pc'")
            .bind(expired_seen)
            .execute(&st.pool)
            .await
            .unwrap();

        let (s, after_expire) =
            call_panel(&app, Method::GET, "/api/collectors", Some(MASTER_TOKEN)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(after_expire["items"][0]["online"], false);

        let (s, status_after_expire) =
            call_panel(&app, Method::GET, "/api/status", Some(MASTER_TOKEN)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(status_after_expire["collectors"][0]["online"], false);
    }

    async fn post_heartbeat_with_headers(
        app: &Router,
        bearer: Option<&str>,
        collector_token: Option<&str>,
        body: &str,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/api/collector/heartbeat")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(tok) = bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        if let Some(tok) = collector_token {
            builder = builder.header("x-collector-token", tok);
        }
        let req = builder.body(Body::from(body.to_string())).expect("req");
        let resp = app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let val: Value = serde_json::from_slice(&bytes).expect("json");
        (status, val)
    }

    #[tokio::test]
    async fn collector_heartbeat_dual_track_bearer_and_revocation() {
        let hb_body = r#"{"name":"desktop-wx","platform":"wechat","version":"0.2.5"}"#;

        // collector_token = None：无 Bearer 返回 503；有效面板/设备 Bearer 返回 200；无效 Bearer 返回 401
        let (app_no_ct, st_no_ct) = test_app(None).await;

        let (s, v) = post_heartbeat_with_headers(&app_no_ct, None, None, hb_body).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(v["error"]["code"], "COLLECTOR_DISABLED");

        let (s, v) = post_heartbeat_with_headers(&app_no_ct, Some("bad-tok"), None, hb_body).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");

        let (s, v) =
            post_heartbeat_with_headers(&app_no_ct, Some(MASTER_TOKEN), None, hb_body).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);

        let pair_ro = devices::create_pair_code(&st_no_ct.pool, Some("phone"), 300_000, false)
            .await
            .expect("pair code");
        let dev_ro = devices::claim_pair_code(&st_no_ct.pool, &pair_ro.code, None)
            .await
            .expect("claim");
        let (s, v) =
            post_heartbeat_with_headers(&app_no_ct, Some(&dev_ro.token), None, hb_body).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(v["error"]["code"], "COLLECTOR_FORBIDDEN");

        let pair = devices::create_pair_code(&st_no_ct.pool, Some("dev"), 300_000, true)
            .await
            .expect("pair code");
        let dev = devices::claim_pair_code(&st_no_ct.pool, &pair.code, None)
            .await
            .expect("claim");
        let (s, v) = post_heartbeat_with_headers(&app_no_ct, Some(&dev.token), None, hb_body).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);

        assert!(
            devices::revoke_device(&st_no_ct.pool, &dev.id)
                .await
                .expect("revoke")
        );
        let (s, v) = post_heartbeat_with_headers(&app_no_ct, Some(&dev.token), None, hb_body).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");

        // collector_token = Some(...)：X-Collector-Token、主令牌与采集设备令牌均可通过；
        // can_collect=false 设备即使同时携带合法 X-Collector-Token 仍 fail-closed 拒为 403；吊销后 401
        let (app_ct, st_ct) = test_app(Some(COLLECTOR_TOKEN)).await;
        let (s, v) = post_heartbeat_with_headers(&app_ct, Some(MASTER_TOKEN), None, hb_body).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);

        let pair_ro2 = devices::create_pair_code(&st_ct.pool, Some("phone2"), 300_000, false)
            .await
            .expect("pair code");
        let dev_ro2 = devices::claim_pair_code(&st_ct.pool, &pair_ro2.code, None)
            .await
            .expect("claim");
        let (s, v) = post_heartbeat_with_headers(
            &app_ct,
            Some(&dev_ro2.token),
            Some(COLLECTOR_TOKEN),
            hb_body,
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(v["error"]["code"], "COLLECTOR_FORBIDDEN");

        let pair2 = devices::create_pair_code(&st_ct.pool, Some("dev2"), 300_000, true)
            .await
            .expect("pair code");
        let dev2 = devices::claim_pair_code(&st_ct.pool, &pair2.code, None)
            .await
            .expect("claim");
        let (s, v) = post_heartbeat_with_headers(&app_ct, Some(&dev2.token), None, hb_body).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);

        assert!(
            devices::revoke_device(&st_ct.pool, &dev2.id)
                .await
                .expect("revoke")
        );
        let (s, v) = post_heartbeat_with_headers(&app_ct, Some(&dev2.token), None, hb_body).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");
    }
}
