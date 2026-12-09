//! 配对码登录与设备管理接口：/api/pair/* 与 /api/devices*。

use crate::api::{CallerAuth, collector_forbidden};
use crate::state::AppState;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use flash_hub_core::devices::{self, DEFAULT_PAIR_TTL_MS, DeviceError, SetDeviceScopeOutcome};
use serde::Deserialize;
use serde_json::json;

fn err_resp(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error": { "code": code, "message": message.into() } })),
    )
        .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct CreatePairReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub can_collect: bool,
}

#[derive(Debug, Deserialize)]
pub struct ClaimPairReq {
    pub code: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateDeviceReq {
    pub can_collect: bool,
}

/// `POST /api/pair/code`（需鉴权）：生成一次性 6 位配对码。
pub async fn create_pair_code(
    State(st): State<AppState>,
    Extension(caller): Extension<CallerAuth>,
    body: Bytes,
) -> Response {
    let req: CreatePairReq = if body.is_empty() {
        CreatePairReq::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(_) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "VALIDATION",
                    "请求体 JSON 格式非法",
                );
            }
        }
    };

    if req.can_collect && !caller.can_collect() {
        return collector_forbidden("仅主令牌或已授权采集设备可签发桌面采集配对码");
    }

    match devices::create_pair_code(
        &st.pool,
        req.name.as_deref(),
        DEFAULT_PAIR_TTL_MS,
        req.can_collect,
    )
    .await
    {
        Ok(created) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "code": created.code,
                "expires_at": created.expires_at,
                "ttl_sec": created.ttl_sec,
                "can_collect": created.can_collect,
            })),
        )
            .into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", e.to_string()),
    }
}

/// `POST /api/pair/claim`（免鉴权 + 全局滑动窗口限频）：凭配对码换取设备令牌。
///
/// 请求体先做 JSON 解析再限频计数：格式非法直接返回统一的 `400 VALIDATION` 信封，
/// 既不走框架默认纯文本 rejection，也不占用失败尝试名额。
pub async fn claim_pair(State(st): State<AppState>, body: Bytes) -> Response {
    if st.pair_limiter.is_limited().await {
        return err_resp(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "尝试过于频繁，请稍后再试",
        );
    }

    let req: ClaimPairReq = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "VALIDATION",
                "请求体 JSON 格式非法",
            );
        }
    };

    match devices::claim_pair_code(&st.pool, &req.code, req.name.as_deref()).await {
        Ok(claimed) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "id": claimed.id,
                "name": claimed.name,
                "token": claimed.token,
                "created_at": claimed.created_at,
                "can_collect": claimed.can_collect,
            })),
        )
            .into_response(),
        Err(DeviceError::InvalidOrExpiredCode) => {
            st.pair_limiter.record_failure().await;
            err_resp(
                StatusCode::BAD_REQUEST,
                "INVALID_CODE",
                "配对码无效或已过期",
            )
        }
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", e.to_string()),
    }
}

/// `GET /api/devices`（需鉴权）：列出已配对设备（不含令牌哈希）。
pub async fn list_devices(State(st): State<AppState>) -> Response {
    match devices::list_devices(&st.pool).await {
        Ok(items) => (StatusCode::OK, Json(json!({ "ok": true, "items": items }))).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", e.to_string()),
    }
}

/// `PATCH /api/devices/{id}`（需鉴权）：更新设备桌面采集权限（防提权，允许降权止损）。
pub async fn update_device(
    State(st): State<AppState>,
    Extension(caller): Extension<CallerAuth>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let req: UpdateDeviceReq = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "VALIDATION",
                "请求体 JSON 格式非法",
            );
        }
    };

    if req.can_collect && !caller.can_collect() {
        return collector_forbidden("仅主令牌或已授权采集设备可授予桌面采集权限");
    }

    match devices::set_device_can_collect(&st.pool, &id, req.can_collect).await {
        Ok(SetDeviceScopeOutcome::Updated) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "id": id,
                "can_collect": req.can_collect,
            })),
        )
            .into_response(),
        Ok(SetDeviceScopeOutcome::NotFound) => {
            err_resp(StatusCode::NOT_FOUND, "NOT_FOUND", "设备不存在")
        }
        Ok(SetDeviceScopeOutcome::Revoked) => err_resp(
            StatusCode::BAD_REQUEST,
            "VALIDATION",
            "已吊销设备无法修改权限",
        ),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", e.to_string()),
    }
}

/// `DELETE /api/devices/{id}`（需鉴权）：吊销设备令牌。
pub async fn revoke_device(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match devices::revoke_device(&st.pool, &id).await {
        Ok(true) => (StatusCode::OK, Json(json!({ "ok": true, "revoked": true }))).into_response(),
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "NOT_FOUND", "设备不存在"),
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

    const MASTER_TOKEN: &str = "master-secret-token";

    async fn test_app() -> (Router, AppState) {
        let dir =
            std::env::temp_dir().join(format!("flashhub-srv-{}", devices::generate_device_id()));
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
            collector_token: None,
            pair_limiter: PairRateLimiter::default(),
            onebot,
            updater,
            backfill_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };

        let router = crate::build_api_router(state.clone());
        (router, state)
    }

    async fn call_json(
        app: &Router,
        method: Method,
        uri: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(tok) = bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        let req = match body {
            Some(v) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .expect("req"),
            None => builder.body(Body::empty()).expect("req"),
        };
        let resp = app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let val: Value = serde_json::from_slice(&bytes).expect("json");
        (status, val)
    }

    async fn call_raw(app: &Router, method: Method, uri: &str, body: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("req");
        let resp = app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let val: Value = serde_json::from_slice(&bytes).expect("json");
        (status, val)
    }

    #[tokio::test]
    async fn pair_claim_auth_last_seen_and_revoke_flow() {
        let (app, st) = test_app().await;

        // 未携带令牌访问受保护接口应返回 401
        let (s, v) = call_json(&app, Method::GET, "/api/devices", None, None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");

        // 使用主令牌创建配对码
        let (s, created) = call_json(
            &app,
            Method::POST,
            "/api/pair/code",
            Some(MASTER_TOKEN),
            Some(json!({"name": "测试手机"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(created["ok"], true);
        assert_eq!(created["ttl_sec"], 300);
        let code = created["code"].as_str().expect("code").to_string();
        assert_eq!(code.len(), 6);

        // 免鉴权认领配对码
        let (s, claimed) = call_json(
            &app,
            Method::POST,
            "/api/pair/claim",
            None,
            Some(json!({"code": code, "name": "iPhone 16"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(claimed["ok"], true);
        assert_eq!(claimed["name"], "iPhone 16");
        let dev_id = claimed["id"].as_str().expect("id").to_string();
        let dev_token = claimed["token"].as_str().expect("token").to_string();

        // 确认库内仅存哈希，不存明文配对码或明文设备令牌
        let plain_code_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pair_codes WHERE code_hash = ?1")
                .bind(&code)
                .fetch_one(&st.pool)
                .await
                .unwrap();
        assert_eq!(plain_code_rows, 0);
        let plain_tok_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM devices WHERE token_hash = ?1")
                .bind(&dev_token)
                .fetch_one(&st.pool)
                .await
                .unwrap();
        assert_eq!(plain_tok_rows, 0);

        // 同一配对码重复 claim 返回 400
        let (s, replay) = call_json(
            &app,
            Method::POST,
            "/api/pair/claim",
            None,
            Some(json!({"code": code})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(replay["error"]["code"], "INVALID_CODE");

        // 将 last_seen_at 置为较早时间，验证设备令牌访问 /api/status 返回 200 并刷新 last_seen_at
        sqlx::query("UPDATE devices SET last_seen_at = 1 WHERE id = ?1")
            .bind(&dev_id)
            .execute(&st.pool)
            .await
            .unwrap();
        let (s, status_body) =
            call_json(&app, Method::GET, "/api/status", Some(&dev_token), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(status_body["ok"], true);

        let refreshed_seen: i64 =
            sqlx::query_scalar("SELECT last_seen_at FROM devices WHERE id = ?1")
                .bind(&dev_id)
                .fetch_one(&st.pool)
                .await
                .unwrap();
        assert!(refreshed_seen > 1);

        // 查询设备列表绝不返回 token_hash
        let (s, list_body) =
            call_json(&app, Method::GET, "/api/devices", Some(&dev_token), None).await;
        assert_eq!(s, StatusCode::OK);
        let items = list_body["items"].as_array().expect("items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], dev_id);
        assert_eq!(items[0]["active"], true);
        assert!(items[0].get("token_hash").is_none());

        // 原有主令牌始终保持 200 兼容
        let (s, _) = call_json(&app, Method::GET, "/api/status", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);

        // 吊销不存在的设备返回 404
        let (s, nf) = call_json(
            &app,
            Method::DELETE,
            "/api/devices/dev_missing",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(nf["error"]["code"], "NOT_FOUND");

        // 吊销该设备后，设备令牌立即返回 401
        let (s, del_body) = call_json(
            &app,
            Method::DELETE,
            &format!("/api/devices/{dev_id}"),
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(del_body["revoked"], true);

        let (s, after_revoke) =
            call_json(&app, Method::GET, "/api/status", Some(&dev_token), None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(after_revoke["error"]["code"], "UNAUTHORIZED");

        // 主令牌依然可用
        let (s, _) = call_json(&app, Method::GET, "/api/status", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
    }

    #[tokio::test]
    async fn empty_body_pair_code_and_expired_code_claim() {
        let (app, st) = test_app().await;

        // 空请求体调用 POST /api/pair/code
        let (s, created) = call_json(
            &app,
            Method::POST,
            "/api/pair/code",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let code = created["code"].as_str().expect("code").to_string();

        // 强制将配对码置为过期
        sqlx::query("UPDATE pair_codes SET expires_at = 1")
            .execute(&st.pool)
            .await
            .unwrap();

        let (s, body) = call_json(
            &app,
            Method::POST,
            "/api/pair/claim",
            None,
            Some(json!({"code": code})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "INVALID_CODE");
    }

    #[tokio::test]
    async fn claim_rate_limit_returns_429_after_threshold() {
        let (app, _st) = test_app().await;

        // 连续 15 次失败尝试均返回 400
        for _ in 0..15 {
            let (s, body) = call_json(
                &app,
                Method::POST,
                "/api/pair/claim",
                None,
                Some(json!({"code": "000000"})),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"]["code"], "INVALID_CODE");
        }

        // 第 16 次触发 429 限频
        let (s, limited) = call_json(
            &app,
            Method::POST,
            "/api/pair/claim",
            None,
            Some(json!({"code": "000000"})),
        )
        .await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(limited["error"]["code"], "RATE_LIMITED");
    }

    #[tokio::test]
    async fn claim_rejects_malformed_body_with_validation_envelope() {
        let (app, _st) = test_app().await;

        // 非法 JSON / 空 body / 缺 code / code 类型错误，统一返回 400 VALIDATION 信封
        for raw in [
            "{not-json",
            "",
            "null",
            "[]",
            r#"{"name":"x"}"#,
            r#"{"code":123}"#,
        ] {
            let (s, v) = call_raw(&app, Method::POST, "/api/pair/claim", raw).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "请求体 {raw:?} 应返回 400");
            assert_eq!(v["ok"], false);
            assert_eq!(v["error"]["code"], "VALIDATION");
            assert_eq!(v["error"]["message"], "请求体 JSON 格式非法");
        }

        // 格式非法不计入限频：连续 20 次仍是 400 VALIDATION 而非 429
        for _ in 0..20 {
            let (s, v) = call_raw(&app, Method::POST, "/api/pair/claim", "{broken").await;
            assert_eq!(s, StatusCode::BAD_REQUEST);
            assert_eq!(v["error"]["code"], "VALIDATION");
        }

        // 失败名额未被占用：合法 JSON 但配对码无效仍走 INVALID_CODE
        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/pair/claim",
            None,
            Some(json!({"code": "000000"})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"]["code"], "INVALID_CODE");
    }

    #[tokio::test]
    async fn device_collector_scope_anti_escalation_status_and_patch() {
        let (app, _st) = test_app().await;

        // 1. 主令牌调用 GET /api/status 返回 auth.kind = "master", can_collect = true
        let (s, st_master) =
            call_json(&app, Method::GET, "/api/status", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            st_master["auth"],
            json!({ "kind": "master", "device_id": null, "can_collect": true })
        );

        // 2. 默认配对码生成 can_collect = false；即使 /api/pair/claim 夹带 can_collect=true 也恒为 false
        let (s, code_v) = call_json(
            &app,
            Method::POST,
            "/api/pair/code",
            Some(MASTER_TOKEN),
            Some(json!({ "name": "手机 PWA" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(code_v["can_collect"], false);

        let (s, claim_v) = call_json(
            &app,
            Method::POST,
            "/api/pair/claim",
            None,
            Some(json!({ "code": code_v["code"], "can_collect": true })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(claim_v["can_collect"], false);
        let phone_id = claim_v["id"].as_str().unwrap().to_string();
        let phone_tok = claim_v["token"].as_str().unwrap().to_string();

        // 手机令牌 GET /api/status 返回 auth = { kind: "device", device_id, can_collect: false }
        let (s, st_phone) =
            call_json(&app, Method::GET, "/api/status", Some(&phone_tok), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            st_phone["auth"],
            json!({ "kind": "device", "device_id": phone_id, "can_collect": false })
        );

        // 3. 手机令牌试图自签 can_collect=true 配对码或通过 PATCH 自授权限一律 403 COLLECTOR_FORBIDDEN
        let (s, err_pair) = call_json(
            &app,
            Method::POST,
            "/api/pair/code",
            Some(&phone_tok),
            Some(json!({ "name": "自签提权", "can_collect": true })),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(err_pair["error"]["code"], "COLLECTOR_FORBIDDEN");

        let (s, err_patch) = call_json(
            &app,
            Method::PATCH,
            &format!("/api/devices/{phone_id}"),
            Some(&phone_tok),
            Some(json!({ "can_collect": true })),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(err_patch["error"]["code"], "COLLECTOR_FORBIDDEN");

        // 4. 主令牌签发 can_collect=true 配对码并认领
        let (s, desk_code) = call_json(
            &app,
            Method::POST,
            "/api/pair/code",
            Some(MASTER_TOKEN),
            Some(json!({ "name": "桌面采集", "can_collect": true })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(desk_code["can_collect"], true);

        let (s, desk_claim) = call_json(
            &app,
            Method::POST,
            "/api/pair/claim",
            None,
            Some(json!({ "code": desk_code["code"] })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(desk_claim["can_collect"], true);
        let desk_id = desk_claim["id"].as_str().unwrap().to_string();
        let desk_tok = desk_claim["token"].as_str().unwrap().to_string();

        let (s, st_desk) = call_json(&app, Method::GET, "/api/status", Some(&desk_tok), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            st_desk["auth"],
            json!({ "kind": "device", "device_id": desk_id, "can_collect": true })
        );

        // 5. PATCH /api/devices/{id} 升级、降权、不存在与已吊销边界
        let (s, up_v) = call_json(
            &app,
            Method::PATCH,
            &format!("/api/devices/{phone_id}"),
            Some(&desk_tok),
            Some(json!({ "can_collect": true })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            up_v,
            json!({ "ok": true, "id": phone_id, "can_collect": true })
        );

        let (s, st_phone_up) =
            call_json(&app, Method::GET, "/api/status", Some(&phone_tok), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(st_phone_up["auth"]["can_collect"], true);

        // 任意有效设备均可执行降权止损（设为 false）
        let (s, down_v) = call_json(
            &app,
            Method::PATCH,
            &format!("/api/devices/{desk_id}"),
            Some(&phone_tok),
            Some(json!({ "can_collect": false })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            down_v,
            json!({ "ok": true, "id": desk_id, "can_collect": false })
        );

        let (s, list_v) =
            call_json(&app, Method::GET, "/api/devices", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        let items = list_v["items"].as_array().unwrap();
        assert_eq!(
            items.iter().find(|i| i["id"] == phone_id).unwrap()["can_collect"],
            true
        );
        assert_eq!(
            items.iter().find(|i| i["id"] == desk_id).unwrap()["can_collect"],
            false
        );

        // 不存在的设备返回 404
        let (s, miss_v) = call_json(
            &app,
            Method::PATCH,
            "/api/devices/dev_missing",
            Some(MASTER_TOKEN),
            Some(json!({ "can_collect": true })),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(miss_v["error"]["code"], "NOT_FOUND");

        // 吊销后修改权限返回 400 VALIDATION
        let (s, _) = call_json(
            &app,
            Method::DELETE,
            &format!("/api/devices/{desk_id}"),
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        let (s, rev_v) = call_json(
            &app,
            Method::PATCH,
            &format!("/api/devices/{desk_id}"),
            Some(MASTER_TOKEN),
            Some(json!({ "can_collect": true })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(rev_v["error"]["code"], "VALIDATION");
    }
}
