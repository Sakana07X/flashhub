//! 角色卡面板接口：/api/personas、/api/persona-folders、/api/persona-bindings。

use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use flash_hub_core::persona::{store, PersonaInput, PersonaView};
use serde::Deserialize;
use serde_json::{json, Value};

type Fail = (StatusCode, Json<Value>);
type Res = Result<Json<Value>, Fail>;

fn bad(msg: impl Into<String>) -> Fail {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": msg.into() })),
    )
}

fn internal(msg: impl Into<String>) -> Fail {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": msg.into() })),
    )
}

fn not_found() -> Fail {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" })))
}

// ---- personas ----

pub async fn list_personas(State(st): State<AppState>) -> Res {
    let rows = store::list(&st.pool)
        .await
        .map_err(|e| internal(e.to_string()))?;
    let items: Vec<PersonaView> = rows.into_iter().map(Into::into).collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn create_persona(State(st): State<AppState>, Json(input): Json<PersonaInput>) -> Res {
    let p = store::create(&st.pool, &input).await.map_err(bad)?;
    Ok(Json(json!(PersonaView::from(p))))
}

pub async fn update_persona(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<PersonaInput>,
) -> Res {
    match store::update(&st.pool, &id, &input).await.map_err(bad)? {
        Some(p) => Ok(Json(json!(PersonaView::from(p)))),
        None => Err(not_found()),
    }
}

pub async fn delete_persona(State(st): State<AppState>, Path(id): Path<String>) -> Res {
    let ok = store::remove(&st.pool, &id).await.map_err(bad)?;
    if ok {
        Ok(Json(json!({ "deleted": true })))
    } else {
        Err(not_found())
    }
}

// ---- folders ----

#[derive(Debug, Deserialize)]
pub struct FolderInput {
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

pub async fn list_folders(State(st): State<AppState>) -> Res {
    let items = store::list_folders(&st.pool)
        .await
        .map_err(|e| internal(e.to_string()))?;
    Ok(Json(json!({ "items": items })))
}

pub async fn create_folder(State(st): State<AppState>, Json(input): Json<FolderInput>) -> Res {
    let f = store::create_folder(
        &st.pool,
        &input.name,
        input.parent_id.as_deref(),
        input.description.as_deref(),
    )
    .await
    .map_err(bad)?;
    Ok(Json(json!(f)))
}

pub async fn delete_folder(State(st): State<AppState>, Path(id): Path<String>) -> Res {
    let ok = store::remove_folder(&st.pool, &id)
        .await
        .map_err(|e| internal(e.to_string()))?;
    if ok {
        Ok(Json(json!({ "deleted": true })))
    } else {
        Err(not_found())
    }
}

// ---- bindings ----

#[derive(Debug, Deserialize)]
pub struct BindingInput {
    pub persona_id: String,
    pub scope: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub priority: i64,
}

pub async fn list_bindings(State(st): State<AppState>) -> Res {
    let items = store::list_bindings(&st.pool)
        .await
        .map_err(|e| internal(e.to_string()))?;
    Ok(Json(json!({ "items": items })))
}

pub async fn upsert_binding(State(st): State<AppState>, Json(input): Json<BindingInput>) -> Res {
    let b = store::upsert_binding(
        &st.pool,
        &input.persona_id,
        &input.scope,
        &input.target,
        input.priority,
    )
    .await
    .map_err(bad)?;
    Ok(Json(json!(b)))
}

pub async fn delete_binding(State(st): State<AppState>, Path(id): Path<i64>) -> Res {
    let ok = store::remove_binding(&st.pool, id)
        .await
        .map_err(|e| internal(e.to_string()))?;
    if ok {
        Ok(Json(json!({ "deleted": true })))
    } else {
        Err(not_found())
    }
}
