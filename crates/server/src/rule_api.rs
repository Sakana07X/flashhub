//! 规则面板接口：/api/rules。

use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use flash_hub_core::rules;
use serde::Deserialize;
use serde_json::{json, Value};

type Fail = (StatusCode, Json<Value>);
type Res = Result<Json<Value>, Fail>;

fn fail(code: StatusCode, kind: &str, msg: impl Into<String>) -> Fail {
    (
        code,
        Json(json!({ "ok": false, "error": { "code": kind, "message": msg.into() } })),
    )
}

fn bad(msg: impl Into<String>) -> Fail {
    fail(StatusCode::BAD_REQUEST, "VALIDATION", msg)
}

fn not_found() -> Fail {
    fail(StatusCode::NOT_FOUND, "NOT_FOUND", "规则不存在")
}

fn internal(msg: impl Into<String>) -> Fail {
    fail(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", msg)
}

fn default_action() -> String {
    "include".to_string()
}

#[derive(Debug, Deserialize)]
pub struct RuleInput {
    pub kind: String,
    pub pattern: String,
    #[serde(default = "default_action")]
    pub action: String,
    #[serde(default)]
    pub priority: i64,
}

#[derive(Debug, Deserialize)]
pub struct RulePatch {
    pub enabled: Option<bool>,
}

/// 改动后立刻重载内存里的规则表，不必等后台刷新周期。
async fn reload(st: &AppState) {
    if let Ok(rs) = rules::load_enabled(&st.pool).await {
        *st.rules.write().await = rs;
    }
}

pub async fn list(State(st): State<AppState>) -> Res {
    let items = rules::list_all(&st.pool)
        .await
        .map_err(|e| internal(e.to_string()))?;
    Ok(Json(json!({ "ok": true, "items": items })))
}

pub async fn create(State(st): State<AppState>, Json(input): Json<RuleInput>) -> Res {
    let kind = input.kind.trim().to_string();
    let action = input.action.trim().to_string();
    rules::validate(&kind, &input.pattern).map_err(|e| bad(e))?;
    if !matches!(action.as_str(), "include" | "exclude") {
        return Err(bad("action 只能是 include 或 exclude"));
    }
    let id = rules::add(
        &st.pool,
        &kind,
        input.pattern.trim(),
        &action,
        input.priority,
    )
    .await
    .map_err(|e| bad(e.to_string()))?;
    reload(&st).await;
    Ok(Json(json!({ "ok": true, "id": id })))
}

pub async fn update(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<RulePatch>,
) -> Res {
    let Some(enabled) = body.enabled else {
        return Err(bad("只支持修改 enabled"));
    };
    match rules::set_enabled(&st.pool, id, enabled).await {
        Ok(true) => {
            reload(&st).await;
            Ok(Json(json!({ "ok": true, "id": id, "enabled": enabled })))
        }
        Ok(false) => Err(not_found()),
        Err(e) => Err(internal(e.to_string())),
    }
}

pub async fn remove(State(st): State<AppState>, Path(id): Path<i64>) -> Res {
    match rules::remove(&st.pool, id).await {
        Ok(true) => {
            reload(&st).await;
            Ok(Json(json!({ "ok": true, "deleted": true })))
        }
        Ok(false) => Err(not_found()),
        Err(e) => Err(internal(e.to_string())),
    }
}
