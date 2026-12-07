//! 面板 API：鉴权中间件与只读查询。
use crate::state::AppState;
use axum::Json;
use axum::extract::{Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use subtle::ConstantTimeEq;

fn constant_time_eq(a: &str, b: &str) -> bool {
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

/// Bearer token 鉴权；支持主令牌与已配对设备令牌。
pub async fn require_token(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let Some(token) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return unauthorized_resp();
    };

    if !st.cfg.server.token.is_empty() && constant_time_eq(token, &st.cfg.server.token) {
        return next.run(req).await;
    }

    match flash_hub_core::devices::authenticate_device(&st.pool, token).await {
        Ok(Some(_)) => next.run(req).await,
        Ok(None) => unauthorized_resp(),
        Err(e) => {
            tracing::warn!(error = %e, "设备令牌校验失败");
            unauthorized_resp()
        }
    }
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
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("id"),
                "platform": r.get::<String, _>("platform"),
                "group_id": r.get::<String, _>("group_id"),
                "group_name": r.get::<Option<String>, _>("group_name"),
                "sender_id": r.get::<String, _>("sender_id"),
                "sender_name": r.get::<Option<String>, _>("sender_name"),
                "message_id": r.get::<String, _>("message_id"),
                "text": r.get::<String, _>("text"),
                "ts": r.get::<i64, _>("ts"),
            })
        })
        .collect();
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

pub async fn list_important(
    State(st): State<AppState>,
    Query(q): Query<LimitQuery>,
) -> Json<Value> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let rows = match sqlx::query(
        "SELECT i.id, i.message_id, i.score, i.category, i.summary, i.action, i.deadline,
                i.notified, i.created_at, m.text, m.group_id, m.group_name, m.sender_name, m.ts
         FROM important i JOIN messages m ON m.id = i.message_id
         ORDER BY i.created_at DESC LIMIT ?1",
    )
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
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("id"),
                "message_id": r.get::<i64, _>("message_id"),
                "score": r.get::<f64, _>("score"),
                "category": r.get::<String, _>("category"),
                "summary": r.get::<String, _>("summary"),
                "action": r.get::<Option<String>, _>("action"),
                "deadline": r.get::<Option<String>, _>("deadline"),
                "notified": r.get::<i64, _>("notified") != 0,
                "created_at": r.get::<i64, _>("created_at"),
                "text": r.get::<String, _>("text"),
                "group_id": r.get::<String, _>("group_id"),
                "group_name": r.get::<Option<String>, _>("group_name"),
                "sender_name": r.get::<Option<String>, _>("sender_name"),
                "ts": r.get::<i64, _>("ts"),
            })
        })
        .collect();
    Json(json!({"ok": true, "items": items}))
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
            return Json(
                json!({"ok": false, "error": {"code": "INTERNAL", "message": e.to_string()}}),
            );
        }
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let payload: String = r.get("payload");
            json!({
                "id": r.get::<i64, _>("id"),
                "kind": r.get::<String, _>("kind"),
                "payload": serde_json::from_str::<Value>(&payload).unwrap_or(Value::Null),
                "status": r.get::<String, _>("status"),
                "retry": r.get::<i64, _>("retry"),
                "created_at": r.get::<i64, _>("created_at"),
                "sent_at": r.get::<Option<i64>, _>("sent_at"),
            })
        })
        .collect();
    Json(json!({"ok": true, "items": items}))
}

/// 面板「发送测试推送」：直接入队一条待推送，走完整出站链路（含频控/静默/回执）。
pub async fn push_test(State(st): State<AppState>, Json(p): Json<PushTestReq>) -> Json<Value> {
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
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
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
        "editable": hot.overrides,
        "api_key_set": hot.api_key_set,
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
            "min_length": hot.filter.min_length,
            "keywords": hot.filter.keywords,
            "group_allow": hot.filter.group_allow,
        },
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

use flash_hub_core::ingest::ingest_batch;
use flash_hub_core::model::{Message, Segment};
use flash_hub_core::sources::Scope;

pub async fn require_collector(State(st): State<AppState>, req: Request, next: Next) -> Response {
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
    if got != Some(expected) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(
                json!({"ok": false, "error": {"code": "UNAUTHORIZED", "message": "采集令牌无效"}}),
            ),
        )
            .into_response();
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

pub async fn ingest(State(st): State<AppState>, Json(body): Json<IngestRequest>) -> Json<Value> {
    let platform = body.platform.unwrap_or_else(|| "qq".into());
    let scope = match body.scope.as_str() {
        "group" => Scope::Group,
        "private" => Scope::Private,
        _ => {
            return Json(
                json!({"ok": false, "error": {"code": "VALIDATION", "message": "scope 非法"}}),
            );
        }
    };
    if body.external_id.trim().is_empty() {
        return Json(
            json!({"ok": false, "error": {"code": "VALIDATION", "message": "external_id 不能为空"}}),
        );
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
        Ok(s) => Json(json!({
            "ok": true,
            "accepted": s.accepted,
            "duplicated": s.duplicated,
            "pending_source": s.pending_source,
            "ignored": s.ignored,
        })),
        Err(e) => {
            Json(json!({"ok": false, "error": {"code": "INTERNAL", "message": e.to_string()}}))
        }
    }
}
