//! 面板 API：鉴权中间件与只读查询。
use crate::state::AppState;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{QueryBuilder, Row, Sqlite};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn internal_json(msg: impl Into<String>) -> Value {
    json!({"ok": false, "error": {"code": "INTERNAL", "message": msg.into()}})
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    let ha = Sha256::digest(a.as_bytes());
    let hb = Sha256::digest(b.as_bytes());
    ha.as_slice().ct_eq(hb.as_slice()).into()
}

fn unauthorized_resp() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"ok": false, "error": {"code": "UNAUTHORIZED", "message": "访问令牌无效"}})),
    )
        .into_response()
}

/// 按 RFC 7235 大小写不敏感解析 `Authorization: Bearer` 令牌。
///
/// 若请求头显式声明了 `Bearer` 方案但令牌为空（如 `"Bearer"` 或 `"Bearer   "`），
/// 返回 `Some("")` 以便采集/面板鉴权统一拒绝为 `401 UNAUTHORIZED`。
pub(crate) fn extract_bearer_token(headers: &axum::http::HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let scheme = raw.get(..6)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let rest = &raw[6..];
    if rest.is_empty() {
        Some("")
    } else if rest.starts_with(|c: char| c.is_ascii_whitespace()) {
        Some(rest.trim())
    } else {
        None
    }
}

/// 调用方鉴权身份：面板主令牌或已配对设备令牌（带最小权限采集开关）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallerAuth {
    Master,
    Device { id: String, can_collect: bool },
}

impl CallerAuth {
    pub(crate) fn can_collect(&self) -> bool {
        match self {
            Self::Master => true,
            Self::Device { can_collect, .. } => *can_collect,
        }
    }
}

/// 校验面板主令牌或未吊销的已配对设备令牌，返回调用方身份与权限上下文。
pub(crate) async fn authenticate_bearer_token(st: &AppState, token: &str) -> Option<CallerAuth> {
    if token.is_empty() {
        return None;
    }
    if !st.cfg.server.token.is_empty() && constant_time_eq(token, &st.cfg.server.token) {
        return Some(CallerAuth::Master);
    }
    match flash_hub_core::devices::authenticate_device_info(&st.pool, token).await {
        Ok(Some(d)) => Some(CallerAuth::Device {
            id: d.id,
            can_collect: d.can_collect,
        }),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(error = %e, "设备令牌校验失败");
            None
        }
    }
}

/// Bearer token 鉴权；支持主令牌与已配对设备令牌，并将 `CallerAuth` 注入请求扩展。
pub async fn require_token(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    let Some(token) = extract_bearer_token(req.headers()).filter(|t| !t.is_empty()) else {
        return unauthorized_resp();
    };

    let Some(auth) = authenticate_bearer_token(&st, token).await else {
        return unauthorized_resp();
    };
    req.extensions_mut().insert(auth);
    next.run(req).await
}

#[derive(Deserialize)]
pub struct MessagesQuery {
    /// 群号或 private:<qq>
    pub source: Option<String>,
    pub q: Option<String>,
    /// 游标：取 id 小于该值的消息
    pub before: Option<i64>,
    pub limit: Option<i64>,
}

pub async fn list_messages(
    State(st): State<AppState>,
    Query(q): Query<MessagesQuery>,
) -> Json<Value> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let src = q.source.unwrap_or_default();
    let kw = q.q.unwrap_or_default();
    let before = q.before.unwrap_or(0);
    let rows = match sqlx::query(
        "SELECT id, platform, group_id, group_name, sender_id, sender_name, message_id, text, ts
         FROM messages
         WHERE (?1 = '' OR group_id = ?1)
           AND (?2 = '' OR text LIKE '%' || ?2 || '%')
           AND (?3 = 0 OR id < ?3)
         ORDER BY ts DESC, id DESC LIMIT ?4",
    )
    .bind(&src)
    .bind(&kw)
    .bind(before)
    .bind(limit)
    .fetch_all(&st.pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return Json(
                json!({"ok": false, "error": {"code": "INTERNAL", "message": e.to_string()}}),
            );
        }
    };
    let items: Vec<Value> = match rows
        .iter()
        .map(|r| -> Result<Value, sqlx::Error> {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "platform": r.try_get::<String, _>("platform")?,
                "group_id": r.try_get::<String, _>("group_id")?,
                "group_name": r.try_get::<Option<String>, _>("group_name")?,
                "sender_id": r.try_get::<String, _>("sender_id")?,
                "sender_name": r.try_get::<Option<String>, _>("sender_name")?,
                "message_id": r.try_get::<String, _>("message_id")?,
                "text": r.try_get::<String, _>("text")?,
                "ts": r.try_get::<i64, _>("ts")?,
            }))
        })
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(items) => items,
        Err(e) => return Json(internal_json(e.to_string())),
    };
    let next = items
        .last()
        .and_then(|v| v.get("id"))
        .and_then(|v| v.as_i64());
    Json(json!({"ok": true, "items": items, "next_before": next}))
}

#[derive(Deserialize)]
pub struct LimitQuery {
    pub limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ImportantQuery {
    pub category: Option<String>,
    pub source: Option<String>,
    pub q: Option<String>,
    pub handled: Option<String>,
    pub has_deadline: Option<String>,
    pub before: Option<i64>,
    pub limit: Option<i64>,
}

pub async fn list_important(
    State(st): State<AppState>,
    Query(q): Query<ImportantQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
        "SELECT i.id, i.message_id, i.score, i.category, i.summary, i.action, i.deadline, \
                i.notified, i.handled, i.handled_at, i.created_at, \
                m.text, m.group_id, m.group_name, m.sender_name, m.ts \
         FROM important i JOIN messages m ON m.id = i.message_id WHERE 1=1",
    );
    if let Some(cat) = q
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        qb.push(" AND i.category = ");
        qb.push_bind(cat);
    }
    if let Some(src) = q.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND m.group_id = ");
        qb.push_bind(src);
    }
    if let Some(kw) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let pat = format!("%{}%", escape_like(kw));
        qb.push(" AND (i.summary LIKE ");
        qb.push_bind(pat.clone());
        qb.push(" ESCAPE '\\' OR COALESCE(i.action, '') LIKE ");
        qb.push_bind(pat.clone());
        qb.push(" ESCAPE '\\' OR m.text LIKE ");
        qb.push_bind(pat);
        qb.push(" ESCAPE '\\')");
    }
    match q.handled.as_deref().map(str::trim) {
        Some("0") => {
            qb.push(" AND i.handled = 0");
        }
        Some("1") => {
            qb.push(" AND i.handled = 1");
        }
        _ => {}
    }
    if matches!(q.has_deadline.as_deref().map(str::trim), Some("1" | "true")) {
        qb.push(" AND i.deadline IS NOT NULL AND TRIM(i.deadline) != ''");
    }
    if let Some(before) = q.before {
        qb.push(" AND i.id < ");
        qb.push_bind(before);
    }
    qb.push(" ORDER BY i.created_at DESC, i.id DESC LIMIT ");
    qb.push_bind(limit);

    let rows = match qb.build().fetch_all(&st.pool).await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(internal_json(e.to_string())),
            )
                .into_response();
        }
    };

    let items: Vec<Value> = match rows
        .iter()
        .map(|r| -> Result<Value, sqlx::Error> {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "message_id": r.try_get::<i64, _>("message_id")?,
                "score": r.try_get::<f64, _>("score")?,
                "category": r.try_get::<String, _>("category")?,
                "summary": r.try_get::<String, _>("summary")?,
                "action": r.try_get::<Option<String>, _>("action")?,
                "deadline": r.try_get::<Option<String>, _>("deadline")?,
                "notified": r.try_get::<i64, _>("notified")? != 0,
                "handled": r.try_get::<i64, _>("handled")? != 0,
                "handled_at": r.try_get::<Option<i64>, _>("handled_at")?,
                "created_at": r.try_get::<i64, _>("created_at")?,
                "text": r.try_get::<String, _>("text")?,
                "group_id": r.try_get::<String, _>("group_id")?,
                "group_name": r.try_get::<Option<String>, _>("group_name")?,
                "sender_name": r.try_get::<Option<String>, _>("sender_name")?,
                "ts": r.try_get::<i64, _>("ts")?,
            }))
        })
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(items) => items,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(internal_json(e.to_string())),
            )
                .into_response();
        }
    };
    let next_before = items
        .last()
        .and_then(|v| v.get("id"))
        .and_then(Value::as_i64);

    let mut categories = st.snapshot().await.categories.clone();
    let hist_cats: Vec<String> = match sqlx::query_scalar(
        "SELECT DISTINCT TRIM(category) AS cat FROM important WHERE TRIM(category) != '' ORDER BY cat ASC",
    )
    .fetch_all(&st.pool)
    .await
    {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(internal_json(e.to_string())))
                .into_response();
        }
    };
    for cat in hist_cats {
        if !categories.iter().any(|c| c == &cat) {
            categories.push(cat);
        }
    }

    let (total, unhandled, with_deadline): (i64, i64, i64) = match sqlx::query_as(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN handled = 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN handled = 0 AND deadline IS NOT NULL AND TRIM(deadline) != '' THEN 1 ELSE 0 END), 0)
         FROM important",
    )
    .fetch_one(&st.pool)
    .await
    {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(internal_json(e.to_string())))
                .into_response();
        }
    };

    let cat_rows: Vec<(String, i64)> = match sqlx::query_as(
        "SELECT TRIM(category) AS cat, COUNT(*)
         FROM important
         WHERE handled = 0 AND TRIM(category) != ''
         GROUP BY TRIM(category)",
    )
    .fetch_all(&st.pool)
    .await
    {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(internal_json(e.to_string())),
            )
                .into_response();
        }
    };

    let mut by_category = serde_json::Map::new();
    for c in &categories {
        by_category.insert(c.clone(), json!(0));
    }
    for (cat, cnt) in cat_rows {
        by_category.insert(cat, json!(cnt));
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "items": items,
            "next_before": next_before,
            "categories": categories,
            "counts": {
                "total": total,
                "unhandled": unhandled,
                "with_deadline": with_deadline,
                "by_category": by_category,
            }
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct ImportantPatch {
    handled: bool,
}

pub async fn patch_important(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    body: Bytes,
) -> Response {
    let Ok(req) = serde_json::from_slice::<ImportantPatch>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": {"code": "VALIDATION", "message": "请求体 JSON 格式非法"}})),
        )
            .into_response();
    };
    let handled_i64 = if req.handled { 1i64 } else { 0i64 };
    let handled_at = if req.handled { Some(now_ms()) } else { None };
    match sqlx::query("UPDATE important SET handled = ?1, handled_at = ?2 WHERE id = ?3")
        .bind(handled_i64)
        .bind(handled_at)
        .bind(id)
        .execute(&st.pool)
        .await
    {
        Ok(res) if res.rows_affected() == 0 => (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": {"code": "NOT_FOUND", "message": "重要消息不存在"}})),
        )
            .into_response(),
        Ok(_) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "id": id,
                "handled": req.handled,
                "handled_at": handled_at,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(internal_json(e.to_string())),
        )
            .into_response(),
    }
}

pub async fn list_pushes(State(st): State<AppState>, Query(q): Query<LimitQuery>) -> Json<Value> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let rows = match sqlx::query(
        "SELECT id, kind, payload, status, retry, created_at, sent_at
         FROM pushes ORDER BY created_at DESC LIMIT ?1",
    )
    .bind(limit)
    .fetch_all(&st.pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return Json(internal_json(e.to_string()));
        }
    };
    let items: Vec<Value> = match rows
        .iter()
        .map(|r| -> Result<Value, sqlx::Error> {
            let payload: String = r.try_get("payload")?;
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "kind": r.try_get::<String, _>("kind")?,
                "payload": serde_json::from_str::<Value>(&payload).unwrap_or(Value::Null),
                "status": r.try_get::<String, _>("status")?,
                "retry": r.try_get::<i64, _>("retry")?,
                "created_at": r.try_get::<i64, _>("created_at")?,
                "sent_at": r.try_get::<Option<i64>, _>("sent_at")?,
            }))
        })
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(items) => items,
        Err(e) => return Json(internal_json(e.to_string())),
    };
    Json(json!({"ok": true, "items": items}))
}

/// 面板「发送测试推送」：直接入队一条待推送，走完整出站链路（含频控/静默/回执）。
pub async fn push_test(State(st): State<AppState>, Json(p): Json<PushTestReq>) -> Json<Value> {
    // 管理员 QQ 未配置时拒绝入队，避免空账号写进 pushes 表让前端误报「已入队」。
    let hot = st.snapshot().await;
    if hot.owner_qq.trim().is_empty() {
        return Json(json!({
            "ok": false,
            "error": {
                "code": "OWNER_NOT_CONFIGURED",
                "message": "尚未配置管理员 / 推送接收 QQ，请先在 QQ 机器人页填写并保存后再测试推送"
            }
        }));
    }
    let summary = p
        .text
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "测试推送：看到这条说明整条出站链路是通的".to_string());
    let payload = serde_json::json!({
        "group_id": "test",
        "group_name": "测试",
        "summary": summary,
        "score": 1.0,
        "deadline": serde_json::Value::Null,
    });
    let now = now_ms();
    match sqlx::query(
        "INSERT INTO pushes (kind, payload, status, created_at) VALUES ('push', ?1, 'pending', ?2)",
    )
    .bind(payload.to_string())
    .bind(now)
    .execute(&st.pool)
    .await
    {
        Ok(r) => Json(json!({ "ok": true, "id": r.last_insert_rowid() })),
        Err(e) => Json(json!({
            "ok": false,
            "error": { "code": "INTERNAL", "message": e.to_string() }
        })),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct PushTestReq {
    pub text: Option<String>,
}

/// 面板「LLM 连通性测试」入参：三个字段全部可选，缺省一律回退当前热配置。
#[derive(Debug, Default, Deserialize)]
pub struct LlmTestReq {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
}

/// 校验模型地址：必须是 `http://` / `https://` 且带非空主机名。
///
/// 复用客户端的解析器，确保「面板保存的地址」与「真正发请求的地址」同一套口径，
/// 并在这里就把内嵌 `user:pass@` 的凭据拦下，避免凭据随地址进入日志或错误响应。
fn validate_llm_base_url(raw: &str) -> Result<(), String> {
    flash_hub_core::llm::client::parse_base_url(raw).map(|_| ())
}

/// 面板「测试连通性」：发一条最小探测请求，成功回预览、失败回脱敏原因。
///
/// 与 `POST /api/push/test` 保持同一契约——**永远 HTTP 200 + `ok` 字段**，
/// 且响应体里的任何错误都经过脱敏，绝不泄露 `api_key`。
pub async fn llm_test(State(st): State<AppState>, Json(p): Json<LlmTestReq>) -> Json<Value> {
    let hot = st.snapshot().await;

    let base_url = p
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| hot.llm_base_url.trim().to_string());
    if let Err(message) = validate_llm_base_url(&base_url) {
        return Json(json!({
            "ok": false,
            "error": { "code": "VALIDATION", "message": message }
        }));
    }

    let model = p
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| hot.llm_text_model.trim().to_string());
    if model.is_empty() {
        return Json(json!({
            "ok": false,
            "error": { "code": "VALIDATION", "message": "尚未填写模型名称，请先在设置中填写后再测试" }
        }));
    }

    let api_key = match p
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match crate::hotcfg::clean_value(raw) {
            Some(cleaned) => cleaned,
            None => {
                return Json(json!({
                    "ok": false,
                    "error": {
                        "code": "VALIDATION",
                        "message": "API Key 看起来是占位符（如 placeholder / <api-key> / __LLM_API_KEY__），请填写真实密钥"
                    }
                }));
            }
        },
        None => match hot.llm_api_key.clone() {
            Some(saved) => saved,
            None => {
                return Json(json!({
                    "ok": false,
                    "error": {
                        "code": "LLM_NOT_CONFIGURED",
                        "message": "尚未配置 LLM API Key，请先填写后再测试"
                    }
                }));
            }
        },
    };

    let started = Instant::now();
    let result = match flash_hub_core::llm::client::LlmClient::new(
        &base_url,
        &api_key,
        &model,
        Duration::from_secs(15),
    ) {
        Ok(client) => client.probe().await,
        Err(e) => Err(e),
    };
    let latency_ms = started.elapsed().as_millis() as i64;

    Json(match result {
        Ok(preview) => json!({
            "ok": true,
            "model": model,
            "latency_ms": latency_ms,
            "reply_preview": preview,
        }),
        Err(e) => json!({
            "ok": false,
            "model": model,
            "latency_ms": latency_ms,
            "error": {
                "code": "LLM_TEST_FAILED",
                "message": crate::sanitize_llm_error(&e.to_string(), Some(&api_key)),
            }
        }),
    })
}

/// 面板「获取模型列表」入参：两个字段全部可选，缺省回退当前热配置。
#[derive(Debug, Default, Deserialize)]
pub struct LlmModelsReq {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
}

/// 面板「获取模型」：拉取 `{base_url}/models` 并回吐解析、排序与推荐结果。
///
/// 与其余测试类接口同契约——**永远 HTTP 200 + `ok` 字段**；`api_key` 允许为空，
/// 以支持无需鉴权的公开目录与本地 Ollama。
pub async fn llm_models(State(st): State<AppState>, Json(p): Json<LlmModelsReq>) -> Json<Value> {
    let hot = st.snapshot().await;

    let base_url = p
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| hot.llm_base_url.trim().to_string());
    if let Err(message) = validate_llm_base_url(&base_url) {
        return Json(json!({
            "ok": false,
            "error": { "code": "VALIDATION", "message": message }
        }));
    }

    // 入参密钥优先；没有入参也不强求已保存密钥——公开目录与本地 Ollama 都不需要 Key。
    let api_key = match p
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match crate::hotcfg::clean_value(raw) {
            Some(cleaned) => Some(cleaned),
            None => {
                return Json(json!({
                    "ok": false,
                    "error": {
                        "code": "VALIDATION",
                        "message": "API Key 看起来是占位符（如 placeholder / <api-key> / __LLM_API_KEY__），请填写真实密钥"
                    }
                }));
            }
        },
        None => hot.llm_api_key.clone(),
    };

    match flash_hub_core::llm::models::fetch_models(
        &base_url,
        api_key.as_deref(),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(list) => Json(json!({
            "ok": true,
            "source_url": list.source_url,
            "provider": list.provider,
            "opencode_compat": list.opencode_compat,
            "total": list.total,
            "recommended": list.recommended,
            "models": list.models,
        })),
        Err(e) => Json(json!({
            "ok": false,
            "error": {
                "code": "LLM_MODELS_FAILED",
                "message": crate::sanitize_llm_error(&e.to_string(), api_key.as_deref()),
            }
        })),
    }
}

pub async fn list_outbound(State(st): State<AppState>) -> Json<Value> {
    let items = flash_hub_core::outbound::recent(&st.pool, 50)
        .await
        .unwrap_or_default();
    Json(json!({ "ok": true, "items": items }))
}

pub async fn get_settings(State(st): State<AppState>) -> Json<Value> {
    let hot = st.snapshot().await;
    Json(json!({
        "ok": true,
        "owner_qq": mask(&hot.owner_qq),
        "owner_qq_source": hot.owner_qq_source,
        "editable": hot.overrides,
        "api_key_set": hot.api_key_set,
        "api_key_source": hot.api_key_source,
        "api_key_file_set": hot.api_key_file_set,
        "categories": hot.categories,
        "llm": {
            "base_url": hot.llm_base_url,
            "text_model": hot.llm_text_model,
            "vision_model": hot.llm_vision_model,
            "enabled": hot.llm.is_some(),
        },
        "vision": { "mode": st.cfg.vision.mode, "max_edge_px": st.cfg.vision.max_edge_px },
        "push": {
            "quiet_hours": quiet_ranges(&hot.push.quiet_hours),
            "max_per_minute": hot.push.max_per_minute,
            "important_threshold": (hot.push.important_threshold as f64 * 100.0).round() / 100.0,
            "merge_window_sec": hot.push.merge_window_sec,
        },
        "filter": {
            "mode": hot.filter.normalized_mode(),
            "min_length": hot.filter.min_length,
            "keywords": hot.filter.keywords,
            "group_allow": hot.filter.group_allow,
        },
        "bot": hot.bot,
        "onebot": {
            "ws_bind": st.cfg.onebot.ws_bind,
            "small_http": st.cfg.onebot.small.http,
            "big_http": st.cfg.onebot.big.http,
        }
    }))
}

/// 成对的起止时间渲染成「HH:MM-HH:MM」，前端每行一个区间。
fn quiet_ranges(pairs: &[String]) -> Vec<String> {
    pairs
        .as_chunks::<2>()
        .0
        .iter()
        .map(|w| format!("{}-{}", w[0], w[1]))
        .collect()
}

fn mask(s: &str) -> String {
    let n = s.chars().count();
    if n <= 4 {
        return "*".repeat(n);
    }
    let head: String = s.chars().take(2).collect();
    let tail: String = s.chars().skip(n - 2).collect();
    format!("{head}{}{tail}", "*".repeat(n - 4))
}

use flash_hub_core::filter::{Decision, evaluate};
use flash_hub_core::ingest::ingest_batch;
use flash_hub_core::model::{Message, Segment};
use flash_hub_core::sources::Scope;

fn collector_unauthorized(message: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"ok": false, "error": {"code": "UNAUTHORIZED", "message": message}})),
    )
        .into_response()
}

pub(crate) fn collector_forbidden(message: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"ok": false, "error": {"code": "COLLECTOR_FORBIDDEN", "message": message}})),
    )
        .into_response()
}

pub async fn require_collector(State(st): State<AppState>, req: Request, next: Next) -> Response {
    if let Some(bearer) = extract_bearer_token(req.headers()) {
        return match authenticate_bearer_token(&st, bearer).await {
            Some(auth) if auth.can_collect() => next.run(req).await,
            Some(_) => collector_forbidden("当前设备令牌仅限面板访问，未授权桌面采集权限"),
            None => collector_unauthorized("采集鉴权令牌无效"),
        };
    }

    let Some(expected) = st.collector_token.as_deref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": {"code": "COLLECTOR_DISABLED", "message": "未配置采集令牌"}})),
        )
            .into_response();
    };
    let got = req
        .headers()
        .get("x-collector-token")
        .and_then(|v| v.to_str().ok());
    if !got.is_some_and(|g| constant_time_eq(g, expected)) {
        return collector_unauthorized("采集令牌无效");
    }
    next.run(req).await
}

#[derive(Deserialize)]
pub struct IngestRequest {
    pub platform: Option<String>,
    pub scope: String,
    pub external_id: String,
    pub name: Option<String>,
    pub messages: Vec<IngestMessage>,
}

#[derive(Deserialize)]
pub struct IngestMessage {
    pub message_id: String,
    pub sender_id: String,
    pub sender_name: Option<String>,
    #[serde(default)]
    pub text: String,
    pub ts: i64,
    #[serde(default)]
    pub segments: Vec<Segment>,
    #[serde(default)]
    pub self_id: Option<String>,
}

/// 采集端 `platform` 归一化：去空白转小写，仅放行 `qq` / `wechat` 与 `[a-z0-9_-]{1,24}`。
fn normalize_platform(raw: Option<&str>) -> Option<String> {
    let Some(raw) = raw else {
        return Some("qq".to_string());
    };
    let platform = raw.trim().to_ascii_lowercase();
    let valid = !platform.is_empty()
        && platform.len() <= 24
        && platform
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    valid.then_some(platform)
}

fn validation_json(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok": false, "error": {"code": "VALIDATION", "message": message.into()}})),
    )
        .into_response()
}

const MAX_BACKFILL_BATCHES: usize = 20;

#[derive(Debug, Default, Deserialize)]
pub struct BackfillReq {
    pub hours: Option<u32>,
    pub limit: Option<usize>,
}

struct BackfillGuard {
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for BackfillGuard {
    fn drop(&mut self) {
        self.flag.store(false, std::sync::atomic::Ordering::Release);
    }
}

fn build_backfill_batch(
    platform: &str,
    group_id: &str,
    messages: Vec<Message>,
) -> flash_hub_core::aggregate::Batch {
    let started_at = messages.first().map(|m| m.ts).unwrap_or(0);
    let ended_at = messages.last().map(|m| m.ts).unwrap_or(started_at);
    let group_name = messages.iter().find_map(|m| {
        m.group_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });
    flash_hub_core::aggregate::Batch {
        group_id: group_id.to_string(),
        group_name,
        platform: platform.to_string(),
        messages,
        started_at,
        ended_at,
    }
}

/// `POST /api/important/backfill`：对近期未判定历史消息执行初筛、分批与 LLM 补判（不入推送队列）。
pub async fn backfill_important(State(st): State<AppState>, body: Bytes) -> Response {
    let req: BackfillReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        BackfillReq::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(_) => return validation_json("请求体 JSON 格式非法"),
        }
    };

    let hours = req.hours.unwrap_or(72);
    if !(1..=168).contains(&hours) {
        return validation_json("hours 需在 1-168 之间");
    }
    let limit = req.limit.unwrap_or(100);
    if !(1..=200).contains(&limit) {
        return validation_json("limit 需在 1-200 之间");
    }

    let hot = st.snapshot().await;
    let Some(llm) = hot
        .llm
        .clone()
        .filter(|_| !hot.llm_text_model.trim().is_empty())
    else {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": false,
                "error": {
                    "code": "LLM_NOT_CONFIGURED",
                    "message": "尚未配置大模型 API Key 或模型名称，请先在「设置 → 模型与分类」完成配置"
                }
            })),
        )
            .into_response();
    };

    if st
        .backfill_running
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_err()
    {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": false,
                "error": {
                    "code": "BACKFILL_IN_PROGRESS",
                    "message": "正在扫描历史消息，请稍候完成后再试"
                }
            })),
        )
            .into_response();
    }
    let _guard = BackfillGuard {
        flag: st.backfill_running.clone(),
    };

    let cutoff_ms = now_ms().saturating_sub((hours as i64) * 3_600_000);
    let rows = match sqlx::query(
        "SELECT id, platform, self_id, group_id, group_name, sender_id, sender_name, message_id, text, ts
         FROM (
             SELECT m.id, m.platform, m.self_id, m.group_id,
                    COALESCE(NULLIF(TRIM(s.name), ''), m.group_name) AS group_name,
                    m.sender_id, m.sender_name, m.message_id, m.text, m.ts
             FROM messages m
             JOIN sources s
               ON s.platform = m.platform
              AND s.status = 'enabled'
              AND s.scope = CASE WHEN m.group_id LIKE 'private:%' THEN 'private' ELSE 'group' END
              AND s.external_id = CASE WHEN m.group_id LIKE 'private:%' THEN SUBSTR(m.group_id, 9) ELSE m.group_id END
             WHERE m.ts >= ?1
               AND NOT EXISTS (SELECT 1 FROM message_judgements mj WHERE mj.message_id = m.id)
               AND NOT EXISTS (SELECT 1 FROM important imp WHERE imp.message_id = m.id)
             ORDER BY m.ts DESC, m.id DESC
             LIMIT ?2
         ) sub
         ORDER BY ts ASC, id ASC",
    )
    .bind(cutoff_ms)
    .bind(limit as i64)
    .fetch_all(&st.pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(internal_json(e.to_string())),
            )
                .into_response();
        }
    };

    let msgs: Vec<Message> = match rows
        .iter()
        .map(|r| -> Result<Message, sqlx::Error> {
            Ok(Message {
                platform: r.try_get("platform")?,
                self_id: r.try_get("self_id")?,
                group_id: r.try_get("group_id")?,
                group_name: r.try_get("group_name")?,
                sender_id: r.try_get("sender_id")?,
                sender_name: r.try_get("sender_name")?,
                message_id: r.try_get("message_id")?,
                text: r.try_get("text")?,
                ts: r.try_get("ts")?,
                segments: Vec::new(),
                db_id: Some(r.try_get("id")?),
            })
        })
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(internal_json(e.to_string())),
            )
                .into_response();
        }
    };

    let scanned = msgs.len();
    let rules = st.rules.read().await.clone();
    let mut filtered_out = 0usize;
    let mut grouped: std::collections::BTreeMap<(String, String), Vec<Message>> =
        std::collections::BTreeMap::new();
    for msg in msgs {
        if evaluate(&msg, &hot.filter, &rules).is_pass() {
            grouped
                .entry((msg.platform.clone(), msg.group_id.clone()))
                .or_default()
                .push(msg);
        } else {
            filtered_out += 1;
        }
    }

    let merge_gap_ms = ((hot.push.merge_window_sec as i64).saturating_mul(1000)).max(30_000);
    let mut all_batches: Vec<flash_hub_core::aggregate::Batch> = Vec::new();
    for ((platform, group_id), group_msgs) in grouped {
        let mut current: Vec<Message> = Vec::new();
        for m in group_msgs {
            let split = if let Some(prev) = current.last() {
                m.ts - prev.ts > merge_gap_ms || current.len() >= 20
            } else {
                false
            };
            if split {
                all_batches.push(build_backfill_batch(&platform, &group_id, current));
                current = Vec::new();
            }
            current.push(m);
        }
        if !current.is_empty() {
            all_batches.push(build_backfill_batch(&platform, &group_id, current));
        }
    }
    all_batches.sort_by_key(|b| (b.started_at, b.ended_at));

    let truncated = all_batches.len() > MAX_BACKFILL_BATCHES;
    let batches_to_run: Vec<_> = all_batches.into_iter().take(MAX_BACKFILL_BATCHES).collect();
    let batches = batches_to_run.len();

    let mut judged_batches = 0usize;
    let mut failed_batches = 0usize;
    let mut important_created = 0usize;
    let mut last_error: Option<String> = None;

    let threshold = hot.push.important_threshold;
    let categories = hot.categories.clone();
    let tz_offset_minutes = hot.push.tz_offset_minutes;

    for batch in batches_to_run {
        let reference_ms = batch.messages.last().map(|m| m.ts);
        match flash_hub_core::llm::judge_with_context(
            &llm,
            &batch,
            &categories,
            tz_offset_minutes,
            reference_ms,
        )
        .await
        {
            Ok(j) => {
                judged_batches += 1;
                let important_inserted = match crate::persist_judgement(
                    &st.pool, &batch, &j, threshold, None,
                )
                .await
                {
                    Ok(out) => out.important_inserted,
                    Err(e) => {
                        tracing::warn!(error = %e, group = %batch.group_id, "回溯判定结果落库失败");
                        false
                    }
                };
                if important_inserted {
                    important_created += 1;
                }
                let mut s = st.stats.lock().await;
                s.judged += 1;
                if important_inserted {
                    s.important += 1;
                }
                s.last_judge_error = None;
                s.last_judge_error_at = None;
            }
            Err(e) => {
                failed_batches += 1;
                let raw_err = e.to_string();
                let sanitized = crate::sanitize_llm_error(&raw_err, hot.llm_api_key.as_deref());
                last_error = Some(sanitized.clone());
                let mut s = st.stats.lock().await;
                s.judge_failed += 1;
                s.last_judge_error = Some(sanitized);
                s.last_judge_error_at = Some(now_ms());
                drop(s);
                if crate::is_permanent_llm_error(&raw_err) {
                    tracing::warn!(
                        group = %batch.group_id,
                        error = %e,
                        "回溯补判命中永久性错误，中止剩余批次"
                    );
                    break;
                }
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "hours": hours,
            "scanned": scanned,
            "filtered_out": filtered_out,
            "batches": batches,
            "judged_batches": judged_batches,
            "failed_batches": failed_batches,
            "important_created": important_created,
            "truncated": truncated,
            "last_error": last_error,
        })),
    )
        .into_response()
}

/// 采集端新入库消息的后续管线：规则过滤 → 窗口聚合（落批后才进 LLM 判定与推送）。
///
/// 与 OneBot 反向 WS 的入库路径保持一致，返回 (passed, rejected) 计数。
async fn run_ingest_pipeline(st: &AppState, messages: Vec<Message>) -> (usize, usize) {
    if messages.is_empty() {
        return (0, 0);
    }
    // 每批只取一次运行时配置与规则快照，避免逐条加锁。
    let hot = st.snapshot().await;
    let rules = st.rules.read().await.clone();
    let mut passed = 0usize;
    let mut rejected = 0usize;
    for message in messages {
        let db_id = message.db_id.unwrap_or_default();
        match evaluate(&message, &hot.filter, &rules) {
            Decision::Pass { reason } => {
                passed += 1;
                st.stats.lock().await.passed += 1;
                tracing::info!(db_id, %reason, "采集来源消息通过过滤");
                let flushed = {
                    let mut agg = st.agg.lock().await;
                    agg.push(message, now_ms())
                };
                // 窗口到期时 push 会提前吐出旧批次，必须交给统一出口，否则该批会被静默丢弃。
                if let Some(batch) = flushed {
                    crate::dispatch_batch(st.clone(), batch).await;
                }
            }
            Decision::Reject { reason } => {
                rejected += 1;
                st.stats.lock().await.rejected += 1;
                tracing::debug!(db_id, %reason, "采集来源消息被过滤");
            }
        }
    }
    (passed, rejected)
}

pub async fn ingest(State(st): State<AppState>, Json(body): Json<IngestRequest>) -> Response {
    let Some(platform) = normalize_platform(body.platform.as_deref()) else {
        return validation_json(
            "platform 仅支持 1-24 位小写字母、数字、下划线或连字符（如 qq、wechat）",
        );
    };
    let max_batch = st.cfg.ingest.max_batch.max(1);
    if body.messages.len() > max_batch {
        return validation_json(format!(
            "单批消息数 {} 超过上限 {max_batch}",
            body.messages.len()
        ));
    }
    let scope = match body.scope.as_str() {
        "group" => Scope::Group,
        "private" => Scope::Private,
        _ => return validation_json("scope 非法"),
    };
    if body.external_id.trim().is_empty() {
        return validation_json("external_id 不能为空");
    }
    let self_id = body
        .messages
        .iter()
        .find_map(|m| m.self_id.clone())
        .unwrap_or_else(|| "collector".to_string());
    let msgs: Vec<Message> = body
        .messages
        .iter()
        .map(|m| Message {
            platform: platform.clone(),
            self_id: m.self_id.clone().unwrap_or_else(|| self_id.clone()),
            group_id: if scope == Scope::Group {
                body.external_id.clone()
            } else {
                format!("private:{}", body.external_id)
            },
            group_name: body.name.clone(),
            sender_id: m.sender_id.clone(),
            sender_name: m.sender_name.clone(),
            message_id: m.message_id.clone(),
            text: m.text.clone(),
            ts: m.ts,
            segments: m.segments.clone(),
            db_id: None,
        })
        .collect();
    match ingest_batch(
        &st.pool,
        &platform,
        scope,
        &body.external_id,
        body.name.as_deref(),
        &msgs,
    )
    .await
    {
        Ok(s) => {
            // 只有真正新入库的消息才进过滤/聚合：重复投递不会重复判定，也不会重复推送。
            let (filtered_passed, filtered_rejected) = run_ingest_pipeline(&st, s.stored).await;
            Json(json!({
                "ok": true,
                "accepted": s.accepted,
                "duplicated": s.duplicated,
                "pending_source": s.pending_source,
                "ignored": s.ignored,
                "filtered_passed": filtered_passed,
                "filtered_rejected": filtered_rejected,
            }))
            .into_response()
        }
        Err(e) => Json(internal_json(e.to_string())).into_response(),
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
    use flash_hub_core::rules::Rule;
    use flash_hub_core::sources;
    use flash_hub_core::store;
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::sync::{Mutex, RwLock};
    use tower::ServiceExt;

    const MASTER_TOKEN: &str = "api-test-master-token";
    const COLLECTOR_TOKEN: &str = "collector-test-token";

    async fn test_app() -> (Router, AppState) {
        test_app_with(None, IngestConfig::default().max_batch).await
    }

    /// 独立临时数据目录，保证各用例的 SQLite 与密钥文件互不串用。
    fn test_dir() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("flashhub-api-{}", devices::generate_device_id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    /// 最小可用配置；`api_key_file` 与 `max_batch` 按用例覆写。
    fn base_config(dir: &std::path::Path, api_key_file: PathBuf, max_batch: usize) -> Config {
        Config {
            server: ServerConfig {
                bind: "127.0.0.1:0".into(),
                token: MASTER_TOKEN.into(),
                data_dir: dir.to_path_buf(),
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
            ingest: IngestConfig {
                max_batch,
                ..IngestConfig::default()
            },
            filter: FilterConfig::default(),
            llm: LlmConfig {
                base_url: String::new(),
                api_key_file,
                text_model: String::new(),
                vision_model: None,
                timeout_ms: 1000,
            },
            vision: VisionConfig::default(),
            push: PushConfig::default(),
            qa: QaConfig::default(),
        }
    }

    /// 采集端用例：显式配置 collector_token 与 ingest.max_batch，其余与 `test_app` 一致。
    async fn test_app_with(collector_token: Option<&str>, max_batch: usize) -> (Router, AppState) {
        let dir = test_dir();
        let cfg = base_config(&dir, PathBuf::from("nonexistent"), max_batch);
        spawn_app(cfg, collector_token).await
    }

    /// 服务端密钥文件由内容决定：`None` 表示不创建文件（读取失败即视为未配置）。
    async fn test_app_with_key_file(key: Option<&str>) -> (Router, AppState) {
        let dir = test_dir();
        let key_path = dir.join("llm.key");
        if let Some(content) = key {
            std::fs::write(&key_path, content).expect("write key");
        }
        let cfg = base_config(&dir, key_path, IngestConfig::default().max_batch);
        spawn_app(cfg, None).await
    }

    /// 管理员 QQ 由配置内容决定：用于校验 `owner_qq_source` 的 none 分支与 /api/health。
    async fn test_app_with_owner_qq(owner: &str) -> (Router, AppState) {
        let dir = test_dir();
        let mut cfg = base_config(
            &dir,
            PathBuf::from("nonexistent"),
            IngestConfig::default().max_batch,
        );
        cfg.owner.qq = owner.to_string();
        spawn_app(cfg, None).await
    }

    /// LLM 连通性测试用：端点与密钥都可控，密钥同时写入服务端密钥文件。
    async fn test_app_with_llm(base_url: &str, key: Option<&str>) -> (Router, AppState) {
        let dir = test_dir();
        let key_path = dir.join("llm.key");
        if let Some(content) = key {
            std::fs::write(&key_path, content).expect("write key");
        }
        let mut cfg = base_config(&dir, key_path, IngestConfig::default().max_batch);
        cfg.llm.base_url = base_url.to_string();
        cfg.llm.text_model = "saved-model".to_string();
        spawn_app(cfg, None).await
    }

    async fn spawn_app(cfg: Config, collector_token: Option<&str>) -> (Router, AppState) {
        let pool = store::open(&cfg.server.data_dir.join("t.sqlite"))
            .await
            .expect("open");
        store::migrate(&pool).await.expect("migrate");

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

    async fn call_raw(
        app: &Router,
        method: Method,
        uri: &str,
        bearer: Option<&str>,
        body: &str,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(tok) = bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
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
    async fn settings_custom_categories_roundtrip_and_validation() {
        let (app, _st) = test_app().await;

        let (s, initial) =
            call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            initial["categories"],
            json!(["通知", "作业", "考试", "活动", "其他"])
        );

        let too_many: Vec<String> = (1..=21).map(|i| format!("分类{i}")).collect();
        let (s, v) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "llm_categories": too_many })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"]["code"], "VALIDATION");

        let (s, v) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "llm_categories": ["正常", "带\n换行"] })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"]["code"], "VALIDATION");

        let (s, v) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "llm_categories": ["一二三四五六七八九十一二三四五六七"] })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"]["code"], "VALIDATION");

        let (s, saved) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "llm_categories": ["  竞赛 ", "科研", "竞赛", ""] })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(saved["ok"], true);
        assert_eq!(saved["editable"]["llm.categories"], "竞赛,科研");

        let (s, after_save) =
            call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(after_save["categories"], json!(["竞赛", "科研"]));

        // 传空数组清除覆盖，恢复默认 5 类
        let (s, cleared) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "llm_categories": [] })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(cleared["editable"].get("llm.categories").is_none());

        let (s, after_clear) =
            call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            after_clear["categories"],
            json!(["通知", "作业", "考试", "活动", "其他"])
        );
    }

    #[tokio::test]
    async fn important_filters_pagination_counts_and_patch() {
        let (app, st) = test_app().await;

        // 构造测试消息与重要条目
        for (idx, (gid, mid, text, ts)) in [
            ("g1", "m1", "周五前交高数作业", 1_000_i64),
            ("g1", "m2", "明天开班会", 2_000_i64),
            ("g2", "m3", "数学建模竞赛报名开始", 3_000_i64),
            ("g2", "m4", "周末校园歌手大赛", 4_000_i64),
        ]
        .iter()
        .enumerate()
        {
            sqlx::query(
                "INSERT INTO messages (platform, self_id, group_id, group_name, sender_id, sender_name, message_id, text, ts)
                 VALUES ('qq', '200', ?1, ?2, 'u1', '张三', ?3, ?4, ?5)",
            )
            .bind(gid)
            .bind(format!("群{gid}"))
            .bind(mid)
            .bind(text)
            .bind(ts)
            .execute(&st.pool)
            .await
            .unwrap();

            let msg_db_id: i64 =
                sqlx::query_scalar("SELECT id FROM messages WHERE message_id = ?1")
                    .bind(mid)
                    .fetch_one(&st.pool)
                    .await
                    .unwrap();

            let (cat, summary, action, deadline, handled, handled_at, created_at) = match idx {
                0 => (
                    "作业",
                    "提交高数作业",
                    Some("上传 PDF"),
                    Some("2026-12-12"),
                    0,
                    None,
                    1_100_i64,
                ),
                1 => (
                    "通知",
                    "明天班会点名",
                    None,
                    Some("   "),
                    1,
                    Some(2_500_i64),
                    2_100_i64,
                ),
                2 => (
                    "竞赛",
                    "数模竞赛报名",
                    Some("填写团队报名表"),
                    Some("2026-12-20"),
                    0,
                    None,
                    3_100_i64,
                ),
                _ => (
                    "活动",
                    "校园歌手大赛",
                    Some("抢票观看"),
                    None,
                    0,
                    None,
                    4_100_i64,
                ),
            };
            sqlx::query(
                "INSERT INTO important (message_id, score, category, summary, action, deadline, notified, handled, handled_at, created_at)
                 VALUES (?1, 0.9, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8)",
            )
            .bind(msg_db_id)
            .bind(cat)
            .bind(summary)
            .bind(action)
            .bind(deadline)
            .bind(handled)
            .bind(handled_at)
            .bind(created_at)
            .execute(&st.pool)
            .await
            .unwrap();
        }

        // 全量查询：验证排序、字段、历史分类并集与 counts
        let (s, all) = call_json(
            &app,
            Method::GET,
            "/api/important",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let items = all["items"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["category"], "活动");
        assert_eq!(items[0]["handled"], false);
        assert_eq!(items[2]["category"], "通知");
        assert_eq!(items[2]["handled"], true);
        assert_eq!(items[2]["handled_at"], 2_500);
        assert_eq!(all["next_before"], items[3]["id"]);
        assert_eq!(
            all["categories"],
            json!(["通知", "作业", "考试", "活动", "其他", "竞赛"])
        );
        assert_eq!(all["counts"]["total"], 4);
        assert_eq!(all["counts"]["unhandled"], 3);
        assert_eq!(all["counts"]["with_deadline"], 2);
        assert_eq!(all["counts"]["by_category"]["通知"], 0);
        assert_eq!(all["counts"]["by_category"]["作业"], 1);
        assert_eq!(all["counts"]["by_category"]["考试"], 0);
        assert_eq!(all["counts"]["by_category"]["活动"], 1);
        assert_eq!(all["counts"]["by_category"]["竞赛"], 1);

        // category + source + handled + has_deadline 筛选
        let (s, by_cat) = call_json(
            &app,
            Method::GET,
            "/api/important?category=%E7%AB%9E%E8%B5%9B",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(by_cat["items"].as_array().unwrap().len(), 1);
        assert_eq!(by_cat["items"][0]["summary"], "数模竞赛报名");

        let (s, by_src) = call_json(
            &app,
            Method::GET,
            "/api/important?source=g1&handled=0",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(by_src["items"].as_array().unwrap().len(), 1);
        assert_eq!(by_src["items"][0]["category"], "作业");

        let (s, by_done) = call_json(
            &app,
            Method::GET,
            "/api/important?handled=1",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(by_done["items"].as_array().unwrap().len(), 1);
        assert_eq!(by_done["items"][0]["category"], "通知");

        let (s, with_dl) = call_json(
            &app,
            Method::GET,
            "/api/important?has_deadline=true",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(with_dl["items"].as_array().unwrap().len(), 2);

        // q 子串搜索覆盖 summary / action / m.text
        let (s, q_action) = call_json(
            &app,
            Method::GET,
            "/api/important?q=PDF",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(q_action["items"].as_array().unwrap().len(), 1);

        let (s, q_text) = call_json(
            &app,
            Method::GET,
            "/api/important?q=%E7%8F%AD%E4%BC%9A",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(q_text["items"].as_array().unwrap().len(), 1);

        // 游标分页
        let (s, p1) = call_json(
            &app,
            Method::GET,
            "/api/important?limit=2",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(p1["items"].as_array().unwrap().len(), 2);
        let cursor = p1["next_before"].as_i64().unwrap();

        let (s, p2) = call_json(
            &app,
            Method::GET,
            &format!("/api/important?limit=2&before={cursor}"),
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(p2["items"].as_array().unwrap().len(), 2);
        let cursor2 = p2["next_before"].as_i64().unwrap();

        let (s, p3) = call_json(
            &app,
            Method::GET,
            &format!("/api/important?limit=2&before={cursor2}"),
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(p3["items"].as_array().unwrap().is_empty());
        assert!(p3["next_before"].is_null());

        // PATCH /api/important/{id}
        let target_id = items[0]["id"].as_i64().unwrap();

        let (s, bad_json) = call_raw(
            &app,
            Method::PATCH,
            &format!("/api/important/{target_id}"),
            Some(MASTER_TOKEN),
            "{broken",
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(bad_json["error"]["code"], "VALIDATION");

        let (s, missing) = call_json(
            &app,
            Method::PATCH,
            "/api/important/999999",
            Some(MASTER_TOKEN),
            Some(json!({ "handled": true })),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(missing["error"]["code"], "NOT_FOUND");

        let (s, marked) = call_json(
            &app,
            Method::PATCH,
            &format!("/api/important/{target_id}"),
            Some(MASTER_TOKEN),
            Some(json!({ "handled": true })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(marked["handled"], true);
        assert!(marked["handled_at"].as_i64().is_some());

        let (s, after_mark) = call_json(
            &app,
            Method::GET,
            "/api/important",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(after_mark["counts"]["unhandled"], 2);
        assert_eq!(after_mark["counts"]["by_category"]["活动"], 0);

        let (s, unmarked) = call_json(
            &app,
            Method::PATCH,
            &format!("/api/important/{target_id}"),
            Some(MASTER_TOKEN),
            Some(json!({ "handled": false })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(unmarked["handled"], false);
        assert!(unmarked["handled_at"].is_null());

        let (s, after_unmark) = call_json(
            &app,
            Method::GET,
            "/api/important",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(after_unmark["counts"]["unhandled"], 3);
        assert_eq!(after_unmark["counts"]["by_category"]["活动"], 1);
    }

    #[tokio::test]
    async fn settings_bot_policy_roundtrip_and_validation() {
        let (app, st) = test_app().await;

        let (s, initial) =
            call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            initial["bot"],
            json!({
                "enabled": true,
                "builtin_commands": true,
                "llm_qa": true,
                "allow_private": true,
                "allow_group": true,
                "send_only_allow_group": false,
                "group_require_at_or_prefix": true,
                "owner_only": true,
                "command_prefix": "/",
            })
        );

        for bad_prefix in ["", " ", "/ ", "a b", "12345", "\n"] {
            let (s, v) = call_json(
                &app,
                Method::PUT,
                "/api/settings",
                Some(MASTER_TOKEN),
                Some(json!({ "bot_command_prefix": bad_prefix })),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "前缀 {bad_prefix:?} 应被拒");
            assert_eq!(v["error"]["code"], "VALIDATION");
        }

        let (s, saved) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({
                "bot_enabled": false,
                "bot_builtin_commands": false,
                "bot_llm_qa": false,
                "bot_allow_private": false,
                "bot_allow_group": false,
                "bot_send_only_allow_group": true,
                "bot_group_require_at_or_prefix": false,
                "bot_owner_only": false,
                "bot_command_prefix": "!"
            })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(saved["ok"], true);
        assert_eq!(saved["saved"].as_array().unwrap().len(), 9);

        let snap = st.snapshot().await;
        assert!(!snap.bot.enabled);
        assert!(!snap.bot.builtin_commands);
        assert!(!snap.bot.llm_qa);
        assert!(!snap.bot.allow_private);
        assert!(!snap.bot.allow_group);
        assert!(snap.bot.send_only_allow_group);
        assert!(!snap.bot.group_require_at_or_prefix);
        assert!(!snap.bot.owner_only);
        assert_eq!(snap.bot.command_prefix, "!");

        let (s, after) =
            call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            after["bot"],
            json!({
                "enabled": false,
                "builtin_commands": false,
                "llm_qa": false,
                "allow_private": false,
                "allow_group": false,
                "send_only_allow_group": true,
                "group_require_at_or_prefix": false,
                "owner_only": false,
                "command_prefix": "!",
            })
        );
    }

    /// `GET /api/settings` 必须透出密钥来源：panel / file / none，并在清除面板密钥后按文件兜底回落。
    #[tokio::test]
    async fn settings_exposes_api_key_source_and_file_fallback() {
        // 既无面板覆盖也无服务端文件：none
        let (app, _st) = test_app().await;
        let (s, v) = call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["api_key_set"], false);
        assert_eq!(v["api_key_source"], "none");
        assert_eq!(v["api_key_file_set"], false);

        // 面板写入真实密钥：panel（且回显仍是脱敏值）
        let (s, put) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "llm_api_key": "sk-panel-live-0001" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(put["ok"], true);
        assert_eq!(put["api_key_source"], "panel");
        assert_eq!(put["api_key_file_set"], false);
        assert_eq!(put["owner_qq_source"], "file");
        let (s, v) = call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["api_key_set"], true);
        assert_eq!(v["api_key_source"], "panel");
        assert_eq!(v["api_key_file_set"], false);
        assert_eq!(v["editable"]["llm.api_key"], "***");

        // 无文件兜底时清除面板密钥：彻底停用
        let (s, put) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "llm_api_key": "" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(put["api_key_source"], "none");
        assert_eq!(put["api_key_file_set"], false);
        let (s, v) = call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["api_key_set"], false);
        assert_eq!(v["api_key_source"], "none");

        // 服务端文件写的是占位符：等同未配置
        let (app_ph, _st) = test_app_with_key_file(Some("placeholder")).await;
        let (s, v) = call_json(
            &app_ph,
            Method::GET,
            "/api/settings",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["api_key_set"], false);
        assert_eq!(v["api_key_source"], "none");
        assert_eq!(v["api_key_file_set"], false);

        // 服务端文件是真实密钥：file，并作为清除面板密钥后的回退
        let (app_file, _st) = test_app_with_key_file(Some("sk-file-live-0002\n")).await;
        let (s, v) = call_json(
            &app_file,
            Method::GET,
            "/api/settings",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["api_key_set"], true);
        assert_eq!(v["api_key_source"], "file");
        assert_eq!(v["api_key_file_set"], true);

        let (s, put) = call_json(
            &app_file,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "llm_api_key": "  sk-panel-override  " })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(put["api_key_source"], "panel");
        assert_eq!(put["api_key_file_set"], true);
        let (s, v) = call_json(
            &app_file,
            Method::GET,
            "/api/settings",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["api_key_source"], "panel");
        assert_eq!(v["api_key_file_set"], true);

        let (s, put) = call_json(
            &app_file,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "llm_api_key": "" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(put["api_key_source"], "file");
        assert_eq!(put["api_key_file_set"], true);
        let (s, v) = call_json(
            &app_file,
            Method::GET,
            "/api/settings",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["api_key_set"], true);
        assert_eq!(v["api_key_source"], "file");
        assert_eq!(v["api_key_file_set"], true);
    }

    /// 管理员 QQ 来源与 /api/health 的 `owner_configured` 必须同步，占位符按未配置处理。
    #[tokio::test]
    async fn settings_reports_owner_qq_source_and_health_owner_flag() {
        // 配置文件里有有效 QQ：来源 file，health 视为已配置
        let (app, _st) = test_app().await;
        let (s, v) = call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["owner_qq_source"], "file");
        assert_eq!(v["owner_qq"], "10*01");
        let (s, h) = call_json(&app, Method::GET, "/api/health", None, None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h["owner_configured"], true);

        // 面板覆盖有效 QQ：来源 panel，脱敏值随之变化
        let (s, put) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "owner_qq": "20002" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(put["owner_qq_source"], "panel");
        let (s, v) = call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["owner_qq_source"], "panel");
        assert_eq!(v["owner_qq"], "20*02");

        // 面板填非数字占位符会被校验拦下，不会污染来源
        let (s, bad) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "owner_qq": "__OWNER_QQ__" })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(bad["error"]["code"], "VALIDATION");
        assert_eq!(
            bad["error"]["message"],
            "管理员 QQ 必须是 5-12 位数字，留空表示清除"
        );

        // 配置留空或写占位符：来源 none、脱敏值为空、health 为 false
        for blank in ["", "  ", "__OWNER_QQ__", "placeholder"] {
            let (app_blank, _st) = test_app_with_owner_qq(blank).await;
            let (s, v) = call_json(
                &app_blank,
                Method::GET,
                "/api/settings",
                Some(MASTER_TOKEN),
                None,
            )
            .await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(v["owner_qq_source"], "none", "{blank:?}");
            assert_eq!(v["owner_qq"], "", "{blank:?}");
            let (s, h) = call_json(&app_blank, Method::GET, "/api/health", None, None).await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(h["owner_configured"], false, "{blank:?}");

            // 面板补填有效 QQ 后热更新：来源 panel 且 health 立即为 true
            let (s, put) = call_json(
                &app_blank,
                Method::PUT,
                "/api/settings",
                Some(MASTER_TOKEN),
                Some(json!({ "owner_qq": "30003" })),
            )
            .await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(put["owner_qq_source"], "panel", "{blank:?}");
            assert_eq!(put["api_key_source"], "none", "{blank:?}");
            assert_eq!(put["api_key_file_set"], false, "{blank:?}");
            let (s, h) = call_json(&app_blank, Method::GET, "/api/health", None, None).await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(h["owner_configured"], true, "{blank:?}");
            let (s, v) = call_json(
                &app_blank,
                Method::GET,
                "/api/settings",
                Some(MASTER_TOKEN),
                None,
            )
            .await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(v["owner_qq_source"], "panel", "{blank:?}");
        }
    }

    /// 未配置管理员 QQ 时测试推送必须拒绝入队，补填后恢复正常。
    #[tokio::test]
    async fn push_test_requires_configured_owner_qq() {
        let (app, st) = test_app_with_owner_qq("").await;

        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/push/test",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "OWNER_NOT_CONFIGURED");
        assert!(v.get("id").is_none());
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pushes")
            .fetch_one(&st.pool)
            .await
            .expect("count");
        assert_eq!(rows, 0, "未配置管理员 QQ 时不应写入 pushes");

        // 面板填入有效管理员 QQ 后热更新，测试推送恢复入队
        let (s, _) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "owner_qq": "20002" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/push/test",
            Some(MASTER_TOKEN),
            Some(json!({ "text": "链路测试" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);
        assert!(v["id"].as_i64().is_some());
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pushes")
            .fetch_one(&st.pool)
            .await
            .expect("count");
        assert_eq!(rows, 1);
    }

    /// 未配置任何密钥时，连通性测试必须明确回 `LLM_NOT_CONFIGURED`，绝不去打上游。
    #[tokio::test]
    async fn llm_test_rejects_when_api_key_missing() {
        // 端点与模型都已配置，只缺密钥：必须落到 LLM_NOT_CONFIGURED 而不是 VALIDATION
        let (app, _st) = test_app_with_llm("https://hub.example/v1", None).await;
        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/test",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "LLM_NOT_CONFIGURED");
        assert_eq!(
            v["error"]["message"],
            "尚未配置 LLM API Key，请先填写后再测试"
        );

        // 入参传占位词同样按未配置处理，返回 VALIDATION
        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/test",
            Some(MASTER_TOKEN),
            Some(json!({ "api_key": "placeholder" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "VALIDATION");

        // 地址与模型名各有一条独立校验（此处用未配置端点/模型的空配置环境）
        let (app, _st) = test_app().await;
        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/test",
            Some(MASTER_TOKEN),
            Some(json!({ "base_url": "ftp://hub.example/v1", "api_key": "sk-live-123456" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["error"]["code"], "VALIDATION");

        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/test",
            Some(MASTER_TOKEN),
            Some(json!({ "base_url": "https://hub.example/v1", "api_key": "sk-live-123456" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "VALIDATION");

        // 未携带令牌一律 401，与其他面板接口一致
        let (s, _) = call_json(&app, Method::POST, "/api/llm/test", None, Some(json!({}))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    /// 已保存配置可用时，空对象入参直接打上游并回 `ok: true` 与延迟、预览。
    #[tokio::test]
    async fn llm_test_uses_saved_config_and_reports_latency() {
        let (base, log, srv) = crate::test_support::spawn_llm_stub(vec![(
            200,
            r#"{"choices":[{"message":{"role":"assistant","content":"pong"}}]}"#,
        )])
        .await;
        let (app, _st) = test_app_with_llm(&base, Some("sk-live-saved-123456")).await;

        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/test",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);
        assert_eq!(v["model"], "saved-model");
        assert_eq!(v["reply_preview"], "pong");
        assert!(v["latency_ms"].as_i64().is_some_and(|ms| ms >= 0));

        let seen = log.lock().await;
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].path, "/v1/chat/completions");
        assert_eq!(seen[0].body["model"], "saved-model");
        assert_eq!(seen[0].body["messages"][0]["content"], "Reply with OK.");
        assert_eq!(
            seen[0].authorization.as_deref(),
            Some("Bearer sk-live-saved-123456")
        );
        drop(seen);
        srv.abort();
    }

    /// 入参覆盖已保存配置后上游返回 400：仍是 HTTP 200 + `ok: false`，且响应体绝不泄露 api_key。
    #[tokio::test]
    async fn llm_test_forwards_upstream_400_without_leaking_api_key() {
        let (saved_base, saved_log, saved_srv) = crate::test_support::spawn_llm_stub(vec![(
            200,
            r#"{"choices":[{"message":{"role":"assistant","content":"saved-pong"}}]}"#,
        )])
        .await;
        let (override_base, override_log, override_srv) = crate::test_support::spawn_llm_stub(vec![(
            400,
            r#"{"error":{"message":"model_not_found for sk-override-9876543210","type":"invalid_request_error"}}"#,
        )])
        .await;
        // 已保存配置指向「会成功」的桩，若入参没有生效就会返回 ok:true，用例随即失败。
        let (app, _st) = test_app_with_llm(&saved_base, Some("sk-live-saved-123456")).await;

        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/test",
            Some(MASTER_TOKEN),
            Some(json!({
                "base_url": override_base,
                "model": "override-model",
                "api_key": "sk-override-9876543210",
            })),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "契约必须是 HTTP 200 + ok:false");
        assert_eq!(v["ok"], false);
        assert_eq!(v["model"], "override-model");
        assert_eq!(v["error"]["code"], "LLM_TEST_FAILED");
        let msg = v["error"]["message"].as_str().expect("应带错误信息");
        assert!(msg.contains("400"), "应带状态码，实际：{msg}");
        assert!(msg.contains("model_not_found"), "应带上游原因，实际：{msg}");

        // 无论入参密钥还是已保存密钥都不得出现在响应体里
        let body = v.to_string();
        assert!(
            !body.contains("sk-override-9876543210"),
            "响应体泄露入参密钥：{body}"
        );
        assert!(
            !body.contains("sk-live-saved-123456"),
            "响应体泄露已保存密钥：{body}"
        );

        assert!(
            saved_log.lock().await.is_empty(),
            "入参 base_url 必须覆盖已保存配置"
        );
        let seen = override_log.lock().await;
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].path, "/v1/chat/completions");
        assert_eq!(seen[0].body["model"], "override-model");
        // 探测体只保留最小必需字段：新版推理模型会拒绝 temperature 与 max_tokens
        assert!(seen[0].body.get("max_tokens").is_none());
        assert!(seen[0].body.get("temperature").is_none());
        assert_eq!(
            seen[0].authorization.as_deref(),
            Some("Bearer sk-override-9876543210")
        );
        drop(seen);
        saved_srv.abort();
        override_srv.abort();
    }

    /// 已保存配置可用时拉模型目录：解析、排序、推荐与来源标识一并回给面板。
    #[tokio::test]
    async fn llm_models_parses_directory_and_recommends_models() {
        let (base, log, srv) = crate::test_support::spawn_llm_stub(vec![(
            200,
            r#"{"object":"list","data":[
                {"id":"text-embedding-4","type":"embedding"},
                {"id":"vendor-v4.1-flash","type":"chat","name":"Vendor V4.1 Flash",
                 "modalities":{"input":["text","image"]},
                 "capabilities":{"tools":true,"reasoning":true,"structured_output":true,"temperature":true},
                 "limit":{"context":1000000,"output":65536},
                 "go":{"featured":true,"zdr":false}},
                {"id":"vendor-k3","type":"chat","capabilities":{"temperature":{"supported":false}}}
            ]}"#,
        )])
        .await;
        let (app, _st) = test_app_with_llm(&base, Some("sk-live-saved-123456")).await;

        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/models",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);
        assert_eq!(v["provider"], "openai-compatible");
        assert_eq!(v["opencode_compat"], false);
        assert_eq!(v["total"], 3);
        assert_eq!(v["recommended"]["text_model"], "vendor-v4.1-flash");
        assert_eq!(v["recommended"]["vision_model"], "vendor-v4.1-flash");

        let models = v["models"].as_array().expect("models 应为数组");
        assert_eq!(
            models[0]["id"], "vendor-v4.1-flash",
            "featured chat 应排最前"
        );
        assert_eq!(models[0]["kind"], "chat");
        assert_eq!(models[0]["capabilities"]["vision"], true);
        assert_eq!(models[0]["capabilities"]["source"], "metadata");
        assert_eq!(models[0]["context_limit"], 1000000);
        assert_eq!(models[0]["featured"], true);
        assert_eq!(models[2]["kind"], "embedding", "embedding 应排到最后");
        let k3 = models
            .iter()
            .find(|m| m["id"] == "vendor-k3")
            .expect("vendor-k3 应存在");
        assert_eq!(k3["capabilities"]["temperature"], false);

        let seen = log.lock().await;
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].path, "/v1/models");
        assert_eq!(
            seen[0].authorization.as_deref(),
            Some("Bearer sk-live-saved-123456")
        );
        drop(seen);
        srv.abort();
    }

    /// 没有任何密钥时也能拉公开目录（本地 Ollama / 免鉴权网关）：请求里绝不带 Authorization。
    #[tokio::test]
    async fn llm_models_allows_public_directory_without_api_key() {
        let (base, log, srv) = crate::test_support::spawn_llm_stub(vec![(
            200,
            r#"{"models":[{"id":"llama3:8b","name":"llama3:8b"}]}"#,
        )])
        .await;
        let (app, _st) = test_app_with_llm(&base, None).await;

        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/models",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);
        assert_eq!(v["total"], 1);
        assert_eq!(v["models"][0]["id"], "llama3:8b");
        assert_eq!(v["models"][0]["capabilities"]["source"], "inferred");

        let seen = log.lock().await;
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0].authorization.is_none(),
            "无密钥时不得发送 Authorization：{:?}",
            seen[0].authorization
        );
        drop(seen);
        srv.abort();
    }

    /// 非法地址与占位词密钥都在打上游之前拦下，返回 VALIDATION。
    #[tokio::test]
    async fn llm_models_validates_base_url_and_placeholder_key() {
        let (app, _st) = test_app_with_llm("https://hub.example/v1", None).await;

        // 未配置地址且入参为空：热配置里的 https://hub.example/v1 合法，因此改用纯空配置场景
        let (app_empty, _st2) = test_app().await;
        let (s, v) = call_json(
            &app_empty,
            Method::POST,
            "/api/llm/models",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "VALIDATION");

        for bad in ["ftp://hub.example/v1", "hub.example/v1", "https://"] {
            let (s, v) = call_json(
                &app,
                Method::POST,
                "/api/llm/models",
                Some(MASTER_TOKEN),
                Some(json!({ "base_url": bad })),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{bad} 返回码应为 200");
            assert_eq!(v["error"]["code"], "VALIDATION", "{bad} 应被拒绝");
        }

        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/models",
            Some(MASTER_TOKEN),
            Some(json!({ "api_key": "placeholder" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["error"]["code"], "VALIDATION");

        // 未带面板令牌同样 401，与其它面板接口一致
        let (s, _) = call_json(&app, Method::POST, "/api/llm/models", None, Some(json!({}))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    /// 内嵌 `user:pass@` 凭据的地址必须被 VALIDATION 拒绝，且响应体绝不回显凭据。
    #[tokio::test]
    async fn llm_endpoints_reject_embedded_url_credentials() {
        let (app, _st) =
            test_app_with_llm("https://hub.example/v1", Some("sk-live-saved-123456")).await;

        for uri in ["/api/llm/test", "/api/llm/models"] {
            for bad in [
                "https://user:secret@example.com/v1",
                "https://user@example.com/v1",
                "http://:secret@127.0.0.1:8080/v1",
            ] {
                let (s, v) = call_json(
                    &app,
                    Method::POST,
                    uri,
                    Some(MASTER_TOKEN),
                    Some(json!({ "base_url": bad })),
                )
                .await;
                assert_eq!(s, StatusCode::OK, "{uri} 必须保持 HTTP 200 契约");
                assert_eq!(v["ok"], false, "{uri} {bad}");
                assert_eq!(v["error"]["code"], "VALIDATION", "{uri} {bad}");
                let message = v["error"]["message"].as_str().expect("应带错误信息");
                assert!(
                    message.contains("用户名或密码"),
                    "{uri} {bad} 应说明拒绝内嵌凭据，实际：{message}"
                );
                let body = v.to_string();
                assert!(!body.contains("secret"), "{uri} 响应体不得回显凭据：{body}");
            }
        }
    }

    /// 上游报错时仍是 HTTP 200 + ok:false，且错误信息脱敏、绝不回显 api_key。
    #[tokio::test]
    async fn llm_models_reports_upstream_error_without_leaking_api_key() {
        let (base, _log, srv) = crate::test_support::spawn_llm_stub(vec![(
            500,
            r#"{"error":{"message":"upstream exploded for sk-models-9876543210"}}"#,
        )])
        .await;
        let (app, _st) = test_app_with_llm(&base, Some("sk-live-saved-123456")).await;

        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/llm/models",
            Some(MASTER_TOKEN),
            Some(json!({
                "base_url": base,
                "api_key": "sk-models-9876543210",
            })),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "契约必须是 HTTP 200 + ok:false");
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "LLM_MODELS_FAILED");
        let message = v["error"]["message"].as_str().expect("应带错误信息");
        assert!(message.contains("500"), "应带状态码，实际：{message}");
        assert!(
            message.contains("upstream exploded"),
            "应带上游原因，实际：{message}"
        );

        let body = v.to_string();
        assert!(
            !body.contains("sk-models-9876543210"),
            "响应体泄露入参密钥：{body}"
        );
        assert!(
            !body.contains("sk-live-saved-123456"),
            "响应体泄露已保存密钥：{body}"
        );
        srv.abort();
    }

    fn collector_body(
        platform: &str,
        scope: &str,
        external_id: &str,
        name: &str,
        messages: Value,
    ) -> Value {
        json!({
            "platform": platform,
            "scope": scope,
            "external_id": external_id,
            "name": name,
            "messages": messages,
        })
    }

    async fn post_collector(app: &Router, token: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/ingest")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-collector-token", token)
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

    /// 采集端新入库消息必须继续走规则过滤 → 窗口聚合，重投不得二次判定。
    #[tokio::test]
    async fn ingest_feeds_filter_and_aggregator_pipeline() {
        let (app, st) = test_app_with(Some(COLLECTOR_TOKEN), 200).await;
        sources::preload_enabled(&st.pool, "wechat", &["room-1".to_string()])
            .await
            .expect("预置微信来源");
        sources::preload_enabled(&st.pool, "qq", &["g-1".to_string()])
            .await
            .expect("预置 QQ 来源");
        {
            let mut rules = st.rules.write().await;
            *rules = vec![Rule {
                id: 1,
                kind: "keyword".into(),
                pattern: "作业".into(),
                action: "include".into(),
                priority: 10,
                enabled: 1,
            }];
        }

        let wechat = collector_body(
            "wechat",
            "group",
            "room-1",
            "实验室群",
            json!([{
                "message_id": "wx-1",
                "sender_id": "wxid_abc",
                "sender_name": "张三",
                "text": "明天10点交作业",
                "ts": 1_764_899_999_000_i64,
            }]),
        );
        let (status, body) = post_collector(&app, COLLECTOR_TOKEN, wechat.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert_eq!(body["accepted"], 1);
        assert_eq!(body["duplicated"], 0);
        assert_eq!(body["filtered_passed"], 1);
        assert_eq!(body["filtered_rejected"], 0);
        assert_eq!(st.stats.lock().await.passed, 1);
        assert!(st.agg.lock().await.pending() >= 1);

        // 重投同一 message_id：判重，且不再进入过滤与聚合
        let (status, again) = post_collector(&app, COLLECTOR_TOKEN, wechat).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(again["accepted"], 0);
        assert_eq!(again["duplicated"], 1);
        assert_eq!(again["filtered_passed"], 0);
        assert_eq!(again["filtered_rejected"], 0);
        assert_eq!(st.stats.lock().await.passed, 1);
        assert_eq!(st.agg.lock().await.pending(), 1);

        // QQ 来源同样进管线（platform 前后空白会被归一化）
        let qq = collector_body(
            " QQ ",
            "group",
            "g-1",
            "通知群",
            json!([{
                "message_id": "qq-1",
                "sender_id": "20001",
                "sender_name": "李四",
                "text": "周五前提交作业",
                "ts": 1_764_900_000_000_i64,
            }]),
        );
        let (status, body) = post_collector(&app, COLLECTOR_TOKEN, qq).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["accepted"], 1);
        assert_eq!(body["filtered_passed"], 1);
        assert_eq!(st.stats.lock().await.passed, 2);
        assert_eq!(st.agg.lock().await.pending(), 2);

        // 未命中规则：进过滤但被拒绝，不产生聚合窗口
        let (status, rejected) = post_collector(
            &app,
            COLLECTOR_TOKEN,
            collector_body(
                "wechat",
                "group",
                "room-1",
                "实验室群",
                json!([{
                    "message_id": "wx-2",
                    "sender_id": "wxid_abc",
                    "text": "中午吃什么好呢",
                    "ts": 1_764_900_001_000_i64,
                }]),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rejected["accepted"], 1);
        assert_eq!(rejected["filtered_passed"], 0);
        assert_eq!(rejected["filtered_rejected"], 1);
        assert_eq!(st.stats.lock().await.rejected, 1);
        assert_eq!(st.agg.lock().await.pending(), 2);
    }

    /// 超 `ingest.max_batch` 与非法 platform 一律 400 VALIDATION。
    #[tokio::test]
    async fn ingest_validates_batch_limit_and_platform() {
        let (app, st) = test_app_with(Some(COLLECTOR_TOKEN), 2).await;
        sources::preload_enabled(&st.pool, "qq", &["g-1".to_string()])
            .await
            .expect("预置 QQ 来源");

        let msg = |id: &str| {
            json!({
                "message_id": id,
                "sender_id": "20001",
                "text": "作业提交提醒",
                "ts": 1_i64,
            })
        };

        let (status, body) = post_collector(
            &app,
            COLLECTOR_TOKEN,
            collector_body(
                "qq",
                "group",
                "g-1",
                "通知群",
                json!([msg("q1"), msg("q2"), msg("q3")]),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"]["code"], "VALIDATION");

        // 恰好达到上限时放行
        let (status, body) = post_collector(
            &app,
            COLLECTOR_TOKEN,
            collector_body(
                "qq",
                "group",
                "g-1",
                "通知群",
                json!([msg("q1"), msg("q2")]),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["accepted"], 2);
        assert_eq!(body["filtered_passed"], 0);

        let too_long = "a".repeat(25);
        for platform in ["we chat!", "", too_long.as_str()] {
            let (status, body) = post_collector(
                &app,
                COLLECTOR_TOKEN,
                collector_body(platform, "group", "g-1", "通知群", json!([])),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "platform={platform}");
            assert_eq!(body["error"]["code"], "VALIDATION");
        }

        // 合法自定义平台（1-24 位 [a-z0-9_-]）不会被拒
        let (status, body) = post_collector(
            &app,
            COLLECTOR_TOKEN,
            collector_body("wechat-2", "group", "g-1", "通知群", json!([])),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
    }

    /// 窗口到期时 `Aggregator::push` 会提前吐出旧批次，必须交给统一出口计数，不能静默丢弃。
    #[tokio::test]
    async fn early_flushed_batch_is_dispatched_not_dropped() {
        let (app, st) = test_app_with(Some(COLLECTOR_TOKEN), 200).await;
        sources::preload_enabled(&st.pool, "qq", &["g-early".to_string()])
            .await
            .expect("预置 QQ 来源");
        {
            let mut rules = st.rules.write().await;
            *rules = vec![Rule {
                id: 1,
                kind: "keyword".into(),
                pattern: "作业".into(),
                action: "include".into(),
                priority: 10,
                enabled: 1,
            }];
        }
        // 窗口跨度为 0：同会话再推一条一定触发「窗口到期提前落批」
        *st.agg.lock().await = Aggregator::new(0);

        let first = collector_body(
            "qq",
            "group",
            "g-early",
            "通知群",
            json!([{
                "message_id": "early-1",
                "sender_id": "20001",
                "text": "第一条作业通知",
                "ts": 1_i64,
            }]),
        );
        let (status, body) = post_collector(&app, COLLECTOR_TOKEN, first).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["filtered_passed"], 1);
        assert_eq!(st.stats.lock().await.batches, 0);
        assert_eq!(st.agg.lock().await.pending(), 1);

        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        let second = collector_body(
            "qq",
            "group",
            "g-early",
            "通知群",
            json!([{
                "message_id": "early-2",
                "sender_id": "20001",
                "text": "第二条作业通知",
                "ts": 2_i64,
            }]),
        );
        let (status, body) = post_collector(&app, COLLECTOR_TOKEN, second).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["filtered_passed"], 1);
        // 旧批次已被提前吐出并进入统一出口：batches 必须 +1，而不是被静默丢弃
        assert_eq!(st.stats.lock().await.batches, 1);
        // 新消息另起一个窗口
        assert_eq!(st.agg.lock().await.pending(), 1);
    }

    async fn post_ingest_with_headers(
        app: &Router,
        bearer: Option<&str>,
        collector_token: Option<&str>,
        body: &Value,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/api/ingest")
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

    async fn pair_device_via_api(app: &Router, can_collect: bool) -> (String, String) {
        let (s, code_v) = call_json(
            app,
            Method::POST,
            "/api/pair/code",
            Some(MASTER_TOKEN),
            Some(json!({ "name": "ingest-desktop", "can_collect": can_collect })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(code_v["can_collect"], can_collect);
        let code = code_v["code"].as_str().expect("code").to_string();

        let (s, claim_v) = call_json(
            app,
            Method::POST,
            "/api/pair/claim",
            None,
            Some(json!({ "code": code })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(claim_v["can_collect"], can_collect);
        (
            claim_v["id"].as_str().expect("id").to_string(),
            claim_v["token"].as_str().expect("token").to_string(),
        )
    }

    /// `POST /api/ingest` 双轨鉴权：X-Collector-Token、面板主令牌、采集设备令牌、最小权限 403 及吊销与 503 语义。
    #[tokio::test]
    async fn ingest_dual_track_auth_and_device_revocation() {
        let sample = collector_body("wechat", "group", "room-auth", "鉴权群", json!([]));

        // 1. collector_token = None 时：
        //    - 无 Authorization: Bearer 仍返回 503 COLLECTOR_DISABLED
        //    - 携带主令牌或 can_collect=true 设备令牌 200 放行
        //    - 携带 can_collect=false 设备令牌返 403 COLLECTOR_FORBIDDEN
        //    - 携带无效 Bearer 令牌返回 401 UNAUTHORIZED
        let (app_no_ct, _) = test_app_with(None, 200).await;

        let (s, v) =
            post_ingest_with_headers(&app_no_ct, None, Some(COLLECTOR_TOKEN), &sample).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(v["error"]["code"], "COLLECTOR_DISABLED");

        let (s, v) =
            post_ingest_with_headers(&app_no_ct, Some("wrong-bearer"), None, &sample).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");

        let (s, v) = post_ingest_with_headers(&app_no_ct, Some(MASTER_TOKEN), None, &sample).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);

        let (_panel_id, panel_tok) = pair_device_via_api(&app_no_ct, false).await;
        let (s, v) = post_ingest_with_headers(&app_no_ct, Some(&panel_tok), None, &sample).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(v["error"]["code"], "COLLECTOR_FORBIDDEN");

        let (dev_id, dev_tok) = pair_device_via_api(&app_no_ct, true).await;
        let (s, v) = post_ingest_with_headers(&app_no_ct, Some(&dev_tok), None, &sample).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);

        let (s, _) = call_json(
            &app_no_ct,
            Method::DELETE,
            &format!("/api/devices/{dev_id}"),
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        let (s, v) = post_ingest_with_headers(&app_no_ct, Some(&dev_tok), None, &sample).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");

        // 2. collector_token = Some(...) 时：
        //    - 正确 X-Collector-Token 通过，错误 X-Collector-Token 返回 401
        //    - can_collect=false 设备即使同时附带合法 X-Collector-Token 仍 fail-closed 拒为 403
        //    - 面板主令牌与 can_collect=true 设备令牌 200 通过，吊销后 401
        let (app_ct, _) = test_app_with(Some(COLLECTOR_TOKEN), 200).await;

        let (s, v) = post_ingest_with_headers(&app_ct, None, Some(COLLECTOR_TOKEN), &sample).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);

        let (s, v) = post_ingest_with_headers(&app_ct, None, Some("wrong-ct"), &sample).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");

        let (_panel_id2, panel_tok2) = pair_device_via_api(&app_ct, false).await;
        let (s, v) =
            post_ingest_with_headers(&app_ct, Some(&panel_tok2), Some(COLLECTOR_TOKEN), &sample)
                .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(v["error"]["code"], "COLLECTOR_FORBIDDEN");

        let (s, v) = post_ingest_with_headers(&app_ct, Some(MASTER_TOKEN), None, &sample).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);

        let (dev_id2, dev_tok2) = pair_device_via_api(&app_ct, true).await;
        let (s, v) = post_ingest_with_headers(&app_ct, Some(&dev_tok2), None, &sample).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], true);

        let (s, _) = call_json(
            &app_ct,
            Method::DELETE,
            &format!("/api/devices/{dev_id2}"),
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        let (s, v) = post_ingest_with_headers(&app_ct, Some(&dev_tok2), None, &sample).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(v["error"]["code"], "UNAUTHORIZED");
    }

    /// RFC 7235 大小写不敏感 `Bearer` 方案与空令牌边界（`"Bearer"` / `"Bearer   "` 一律 401，不落入 503）。
    #[tokio::test]
    async fn bearer_case_insensitive_and_empty_token_returns_401() {
        let (app_no_ct, _) = test_app_with(None, 200).await;
        let sample = collector_body("wechat", "group", "room-rfc", "RFC群", json!([]));

        for auth_val in [
            format!("BEARER {MASTER_TOKEN}"),
            format!("bEaReR   {MASTER_TOKEN}  "),
        ] {
            let req = Request::builder()
                .method(Method::POST)
                .uri("/api/ingest")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, auth_val)
                .body(Body::from(sample.to_string()))
                .expect("req");
            let resp = app_no_ct.clone().oneshot(req).await.expect("oneshot");
            assert_eq!(resp.status(), StatusCode::OK);
        }

        // 即使未配置 collector_token，显式传 "Bearer" 或 "Bearer   " 也必须统一返 401 而非 503
        for empty_bearer in ["Bearer", "Bearer   ", "bearer"] {
            let req = Request::builder()
                .method(Method::POST)
                .uri("/api/ingest")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, empty_bearer)
                .body(Body::from(sample.to_string()))
                .expect("req");
            let resp = app_no_ct.clone().oneshot(req).await.expect("oneshot");
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "header={empty_bearer:?}"
            );
            let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .expect("body");
            let val: Value = serde_json::from_slice(&bytes).expect("json");
            assert_eq!(val["error"]["code"], "UNAUTHORIZED");
        }

        // 同时存在 Bearer 与有效的 X-Collector-Token 时，以 Bearer 为准（Bearer 无效则拒绝）
        let (app_ct, _) = test_app_with(Some(COLLECTOR_TOKEN), 200).await;
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/ingest")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, "Bearer")
            .header("x-collector-token", COLLECTOR_TOKEN)
            .body(Body::from(sample.to_string()))
            .expect("req");
        let resp = app_ct.clone().oneshot(req).await.expect("oneshot");
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn settings_filter_mode_roundtrip_and_validation() {
        let (app, st) = test_app().await;

        let (s, initial) =
            call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(initial["filter"]["mode"], "smart");

        let (s, bad) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "filter_mode": "turbo" })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(bad["error"]["code"], "VALIDATION");
        assert_eq!(bad["error"]["message"], "过滤模式仅支持 smart 或 strict");

        let (s, saved) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "filter_mode": " STRICT " })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(saved["ok"], true);
        assert_eq!(saved["editable"]["filter.mode"], "strict");
        assert_eq!(st.snapshot().await.filter.normalized_mode(), "strict");

        let (s, after_strict) =
            call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(after_strict["filter"]["mode"], "strict");

        let (s, saved_smart) = call_json(
            &app,
            Method::PUT,
            "/api/settings",
            Some(MASTER_TOKEN),
            Some(json!({ "filter_mode": "Smart" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(saved_smart["editable"]["filter.mode"], "smart");

        let (s, after_smart) =
            call_json(&app, Method::GET, "/api/settings", Some(MASTER_TOKEN), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(after_smart["filter"]["mode"], "smart");
    }

    #[tokio::test]
    async fn backfill_validates_params_and_requires_llm() {
        let (app, _st) = test_app().await;

        for bad_body in [
            json!({ "hours": 0 }),
            json!({ "hours": 169 }),
            json!({ "hours": 999 }),
            json!({ "limit": 0 }),
            json!({ "limit": 201 }),
            json!({ "limit": 500 }),
        ] {
            let (s, v) = call_json(
                &app,
                Method::POST,
                "/api/important/backfill",
                Some(MASTER_TOKEN),
                Some(bad_body.clone()),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "body={bad_body}");
            assert_eq!(v["ok"], false);
            assert_eq!(v["error"]["code"], "VALIDATION");
        }

        let (s, v) = call_raw(
            &app,
            Method::POST,
            "/api/important/backfill",
            Some(MASTER_TOKEN),
            "{not-json",
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"]["code"], "VALIDATION");

        let (s, v) = call_json(
            &app,
            Method::POST,
            "/api/important/backfill",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "LLM_NOT_CONFIGURED");
    }

    #[tokio::test]
    async fn backfill_end_to_end_filters_injects_context_writes_important_without_push_and_is_idempotent()
     {
        let (base, reqs, srv) = crate::test_support::spawn_llm_stub(vec![(
            200,
            r#"{"choices":[{"message":{"role":"assistant","content":"{\"important\":true,\"score\":0.92,\"category\":\"通知\",\"summary\":\"明天下午3点在A101开项目进度会\",\"action\":\"准时参会\",\"deadline\":\"2026-12-10T15:00:00+08:00\"}"}}]}"#,
        )])
        .await;

        let (app, st) = test_app_with_llm(&base, Some("sk-backfill-live-key")).await;
        let now = now_ms();

        // 1. 已启用群（含会议通知 + 短闲聊）
        sqlx::query(
            "INSERT INTO sources (platform, scope, external_id, name, status, last_seen_at)
             VALUES ('wechat', 'group', 'room-enabled', '软件工程一班通知群', 'enabled', ?1)",
        )
        .bind(now)
        .execute(&st.pool)
        .await
        .expect("enabled source");

        // 2. 待审群与已忽略群（即使消息很长也必须被忽略）
        sqlx::query(
            "INSERT INTO sources (platform, scope, external_id, name, status, last_seen_at)
             VALUES ('wechat', 'group', 'room-pending', '待审测试群', 'pending', ?1),
                    ('wechat', 'group', 'room-ignored', '已忽略群', 'ignored', ?1)",
        )
        .bind(now)
        .execute(&st.pool)
        .await
        .expect("other sources");

        for (gid, gname, mid, text, offset_ms) in [
            (
                "room-enabled",
                None,
                "m-notice",
                "明天下午3点在A101开项目进度会，请各位同学准时参加",
                60_000_i64,
            ),
            ("room-enabled", None, "m-short", "收到", 30_000_i64),
            (
                "room-pending",
                Some("待审测试群"),
                "m-pending",
                "待审群里的长通知明天下午两点开会请不要扫描到",
                20_000_i64,
            ),
            (
                "room-ignored",
                Some("已忽略群"),
                "m-ignored",
                "已忽略群里的长通知明天下午两点开会请不要扫描到",
                10_000_i64,
            ),
        ] {
            sqlx::query(
                "INSERT INTO messages (platform, self_id, group_id, group_name, sender_id, sender_name, message_id, text, ts)
                 VALUES ('wechat', 'wx_me', ?1, ?2, 'wx_u1', '李老师', ?3, ?4, ?5)",
            )
            .bind(gid)
            .bind(gname)
            .bind(mid)
            .bind(text)
            .bind(now - offset_ms)
            .execute(&st.pool)
            .await
            .expect("insert msg");
        }

        // 并发锁占用时必须返回 BACKFILL_IN_PROGRESS
        st.backfill_running
            .store(true, std::sync::atomic::Ordering::Release);
        let (s, busy) = call_json(
            &app,
            Method::POST,
            "/api/important/backfill",
            Some(MASTER_TOKEN),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(busy["ok"], false);
        assert_eq!(busy["error"]["code"], "BACKFILL_IN_PROGRESS");
        st.backfill_running
            .store(false, std::sync::atomic::Ordering::Release);

        // 首次回溯补判
        let (s, res1) = call_json(
            &app,
            Method::POST,
            "/api/important/backfill",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(res1["ok"], true);
        assert_eq!(res1["hours"], 72);
        assert_eq!(res1["scanned"], 2);
        assert_eq!(res1["filtered_out"], 1);
        assert_eq!(res1["batches"], 1);
        assert_eq!(res1["judged_batches"], 1);
        assert_eq!(res1["failed_batches"], 0);
        assert_eq!(res1["important_created"], 1);
        assert_eq!(res1["truncated"], false);
        assert!(res1["last_error"].is_null());

        // 验证注入 LLM 的提示词包含真实群名与参考时间
        {
            let recorded = reqs.lock().await;
            assert_eq!(recorded.len(), 1);
            let user_prompt = recorded[0].body["messages"][1]["content"]
                .as_str()
                .expect("user prompt");
            assert!(
                user_prompt.contains("群：软件工程一班通知群 (room-enabled)"),
                "实际：{user_prompt}"
            );
            assert!(user_prompt.contains("参考时间："), "实际：{user_prompt}");
        }

        // 验证写入 important 且未写 pushes（notified = 0），且短闲聊未写入 message_judgements
        let imp_count: (i64, i64) =
            sqlx::query_as("SELECT COUNT(*), COALESCE(SUM(notified), 0) FROM important")
                .fetch_one(&st.pool)
                .await
                .expect("imp");
        assert_eq!(imp_count, (1, 0));

        let push_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pushes")
            .fetch_one(&st.pool)
            .await
            .expect("pushes");
        assert_eq!(push_count, 0, "回溯补判绝不入推送队列");

        let mj_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM message_judgements")
            .fetch_one(&st.pool)
            .await
            .expect("mj");
        assert_eq!(mj_count, 1, "仅判定通过的批次写入 message_judgements");

        // 二次调用：仅剩被过滤的短闲聊（未进 message_judgements），不触发 LLM、不新增 important
        let (s, res2) = call_json(
            &app,
            Method::POST,
            "/api/important/backfill",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(res2["ok"], true);
        assert_eq!(res2["batches"], 0);
        assert_eq!(res2["judged_batches"], 0);
        assert_eq!(res2["important_created"], 0);
        assert_eq!(reqs.lock().await.len(), 1);

        // 清理掉未被规则放行的短闲聊后再次回溯：彻底空扫描 scanned=0, important_created=0
        sqlx::query("DELETE FROM messages WHERE message_id = 'm-short'")
            .execute(&st.pool)
            .await
            .expect("delete short");
        let (s, res3) = call_json(
            &app,
            Method::POST,
            "/api/important/backfill",
            Some(MASTER_TOKEN),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(res3["ok"], true);
        assert_eq!(res3["scanned"], 0);
        assert_eq!(res3["important_created"], 0);

        srv.abort();
    }
}
