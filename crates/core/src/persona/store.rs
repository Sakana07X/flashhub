use super::{
    DEFAULT_PERSONA_ID, DEFAULT_SYSTEM_PROMPT, Dialog, Persona, PersonaInput, is_valid_scope,
    validate,
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn new_id(prefix: char) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}{nanos:x}")
}

fn json_list(v: &Option<Vec<String>>) -> Result<Option<String>, String> {
    match v {
        None => Ok(None),
        Some(items) => serde_json::to_string(items)
            .map(Some)
            .map_err(|e| e.to_string()),
    }
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(db) if db.is_unique_violation())
}

/// 启动时确保 default 角色存在（对齐 AstrBot PersonaManager.initialize）。
pub async fn ensure_default(pool: &SqlitePool) -> anyhow::Result<()> {
    let ts = now();
    sqlx::query(
        "INSERT INTO personas
           (persona_id, name, system_prompt, begin_dialogs, tools, skills, custom_error_message, folder_id, sort_order, created_at, updated_at)
         VALUES (?1, '默认', ?2, '[]', NULL, NULL, NULL, NULL, 0, ?3, ?3)
         ON CONFLICT (persona_id) DO NOTHING",
    )
    .bind(DEFAULT_PERSONA_ID)
    .bind(DEFAULT_SYSTEM_PROMPT)
    .bind(ts)
    .execute(pool)
    .await?;
    // 兼容早期版本：default 行曾以空名字写入。
    sqlx::query("UPDATE personas SET name = '默认' WHERE persona_id = ?1 AND name = ''")
        .bind(DEFAULT_PERSONA_ID)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn list(pool: &SqlitePool) -> anyhow::Result<Vec<Persona>> {
    Ok(sqlx::query_as::<_, Persona>(
        "SELECT * FROM personas ORDER BY sort_order ASC, persona_id ASC",
    )
    .fetch_all(pool)
    .await?)
}

pub async fn get(pool: &SqlitePool, id: &str) -> anyhow::Result<Option<Persona>> {
    Ok(
        sqlx::query_as::<_, Persona>("SELECT * FROM personas WHERE persona_id = ?1")
            .bind(id)
            .fetch_optional(pool)
            .await?,
    )
}

pub async fn create(pool: &SqlitePool, input: &PersonaInput) -> Result<Persona, String> {
    validate(input)?;
    let id = input
        .persona_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| new_id('p'));
    if id == DEFAULT_PERSONA_ID {
        return Err("default 是内置角色，换一个 id".into());
    }
    let ts = now();
    let dialogs = serde_json::to_string(&input.begin_dialogs).map_err(|e| e.to_string())?;
    let tools = json_list(&input.tools)?;
    let skills = json_list(&input.skills)?;
    sqlx::query(
        "INSERT INTO personas
           (persona_id, name, system_prompt, begin_dialogs, tools, skills, custom_error_message, folder_id, sort_order, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
    )
    .bind(&id)
    .bind(input.name.clone().unwrap_or_default())
    .bind(input.system_prompt.trim())
    .bind(dialogs)
    .bind(tools)
    .bind(skills)
    .bind(input.custom_error_message.clone())
    .bind(input.folder_id.clone())
    .bind(input.sort_order.unwrap_or(0))
    .bind(ts)
    .execute(pool)
    .await
    .map_err(|e| {
        if is_unique_violation(&e) {
            "persona_id 已存在".to_string()
        } else {
            e.to_string()
        }
    })?;
    get(pool, &id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "写入后读取失败".to_string())
}

pub async fn update(
    pool: &SqlitePool,
    id: &str,
    input: &PersonaInput,
) -> Result<Option<Persona>, String> {
    validate(input)?;
    let ts = now();
    let dialogs = serde_json::to_string(&input.begin_dialogs).map_err(|e| e.to_string())?;
    let tools = json_list(&input.tools)?;
    let skills = json_list(&input.skills)?;
    let res = sqlx::query(
        "UPDATE personas SET
           name = ?2, system_prompt = ?3, begin_dialogs = ?4, tools = ?5, skills = ?6,
           custom_error_message = ?7, folder_id = ?8, sort_order = ?9, updated_at = ?10
         WHERE persona_id = ?1",
    )
    .bind(id)
    .bind(input.name.clone().unwrap_or_default())
    .bind(input.system_prompt.trim())
    .bind(dialogs)
    .bind(tools)
    .bind(skills)
    .bind(input.custom_error_message.clone())
    .bind(input.folder_id.clone())
    .bind(input.sort_order.unwrap_or(0))
    .bind(ts)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    get(pool, id).await.map_err(|e| e.to_string())
}

pub async fn remove(pool: &SqlitePool, id: &str) -> Result<bool, String> {
    if id == DEFAULT_PERSONA_ID {
        return Err("default 角色不能删除".into());
    }
    let res = sqlx::query("DELETE FROM personas WHERE persona_id = ?1")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(res.rows_affected() > 0)
}

// ---- 文件夹 ----

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PersonaFolder {
    pub folder_id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub description: Option<String>,
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

pub async fn list_folders(pool: &SqlitePool) -> anyhow::Result<Vec<PersonaFolder>> {
    Ok(sqlx::query_as::<_, PersonaFolder>(
        "SELECT * FROM persona_folders ORDER BY sort_order ASC, name ASC",
    )
    .fetch_all(pool)
    .await?)
}

pub async fn create_folder(
    pool: &SqlitePool,
    name: &str,
    parent_id: Option<&str>,
    description: Option<&str>,
) -> Result<PersonaFolder, String> {
    if name.trim().is_empty() {
        return Err("name 不能为空".into());
    }
    let id = new_id('f');
    let ts = now();
    sqlx::query(
        "INSERT INTO persona_folders (folder_id, name, parent_id, description, sort_order, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5)",
    )
    .bind(&id)
    .bind(name.trim())
    .bind(parent_id)
    .bind(description)
    .bind(ts)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(PersonaFolder {
        folder_id: id,
        name: name.trim().to_string(),
        parent_id: parent_id.map(str::to_string),
        description: description.map(str::to_string),
        sort_order: 0,
        created_at: ts,
        updated_at: ts,
    })
}

pub async fn remove_folder(pool: &SqlitePool, id: &str) -> anyhow::Result<bool> {
    let res = sqlx::query("DELETE FROM persona_folders WHERE folder_id = ?1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

// ---- 绑定 ----

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PersonaBinding {
    pub id: i64,
    pub persona_id: String,
    pub scope: String,
    pub target: String,
    pub priority: i64,
    pub created_at: i64,
}

/// 查某个作用域绑定到哪个角色卡。
pub async fn binding_persona(
    pool: &SqlitePool,
    scope: &str,
    target: &str,
) -> anyhow::Result<Option<String>> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT persona_id FROM persona_bindings WHERE scope = ?1 AND target = ?2")
            .bind(scope)
            .bind(target)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(p,)| p))
}

pub async fn list_bindings(pool: &SqlitePool) -> anyhow::Result<Vec<PersonaBinding>> {
    Ok(sqlx::query_as::<_, PersonaBinding>(
        "SELECT * FROM persona_bindings ORDER BY scope ASC, target ASC",
    )
    .fetch_all(pool)
    .await?)
}

pub async fn upsert_binding(
    pool: &SqlitePool,
    persona_id: &str,
    scope: &str,
    target: &str,
    priority: i64,
) -> Result<PersonaBinding, String> {
    if !is_valid_scope(scope) {
        return Err("scope 必须是 global/platform/account/conversation".into());
    }
    if get(pool, persona_id)
        .await
        .map_err(|e| e.to_string())?
        .is_none()
    {
        return Err("persona_id 不存在".into());
    }
    let ts = now();
    sqlx::query(
        "INSERT INTO persona_bindings (persona_id, scope, target, priority, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (scope, target) DO UPDATE SET
           persona_id = excluded.persona_id,
           priority = excluded.priority",
    )
    .bind(persona_id)
    .bind(scope)
    .bind(target)
    .bind(priority)
    .bind(ts)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    let row = sqlx::query_as::<_, PersonaBinding>(
        "SELECT * FROM persona_bindings WHERE scope = ?1 AND target = ?2",
    )
    .bind(scope)
    .bind(target)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row)
}

pub async fn remove_binding(pool: &SqlitePool, id: i64) -> anyhow::Result<bool> {
    let res = sqlx::query("DELETE FROM persona_bindings WHERE id = ?1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

/// 把行解码成视图（给 API 与后续 select 用）。
pub fn view(p: Persona) -> super::PersonaView {
    p.into()
}

/// 便捷：解析开场对话。
pub fn dialogs_of(p: &Persona) -> Vec<Dialog> {
    serde_json::from_str(&p.begin_dialogs).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store as db;

    async fn fresh() -> SqlitePool {
        let dir = std::env::temp_dir().join(format!("flashhub-persona-{}", new_id('t')));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pool = db::open(&dir.join("t.sqlite")).await.expect("open");
        db::migrate(&pool).await.expect("migrate");
        pool
    }

    fn input(id: &str) -> PersonaInput {
        PersonaInput {
            persona_id: Some(id.to_string()),
            name: Some("测试".into()),
            system_prompt: "你是测试角色".into(),
            begin_dialogs: vec![
                Dialog {
                    role: "user".into(),
                    content: "你好".into(),
                },
                Dialog {
                    role: "assistant".into(),
                    content: "你好呀".into(),
                },
            ],
            tools: Some(vec!["search_messages".into()]),
            skills: None,
            custom_error_message: None,
            folder_id: None,
            sort_order: Some(1),
        }
    }

    #[tokio::test]
    async fn default_persona_is_created_once() {
        let pool = fresh().await;
        ensure_default(&pool).await.unwrap();
        ensure_default(&pool).await.unwrap();
        let all = list(&pool).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].persona_id, DEFAULT_PERSONA_ID);
        assert_eq!(all[0].system_prompt, DEFAULT_SYSTEM_PROMPT);
    }

    #[tokio::test]
    async fn create_update_delete_roundtrip() {
        let pool = fresh().await;
        let p = create(&pool, &input("lab-ta")).await.unwrap();
        assert_eq!(p.persona_id, "lab-ta");
        assert_eq!(dialogs_of(&p).len(), 2);
        assert_eq!(p.tools.as_deref(), Some("[\"search_messages\"]"));

        let mut upd = input("lab-ta");
        upd.system_prompt = "改过的".into();
        upd.begin_dialogs.clear();
        let p2 = update(&pool, "lab-ta", &upd).await.unwrap().unwrap();
        assert_eq!(p2.system_prompt, "改过的");
        assert_eq!(p2.begin_dialogs, "[]");

        assert!(remove(&pool, "lab-ta").await.unwrap());
        assert!(get(&pool, "lab-ta").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn validation_rejects_bad_input() {
        let pool = fresh().await;
        let mut odd = input("x");
        odd.begin_dialogs.pop();
        assert!(create(&pool, &odd).await.unwrap_err().contains("偶数"));

        let mut empty = input("y");
        empty.system_prompt = "   ".into();
        assert!(
            create(&pool, &empty)
                .await
                .unwrap_err()
                .contains("system_prompt")
        );

        assert!(
            create(&pool, &input(DEFAULT_PERSONA_ID))
                .await
                .unwrap_err()
                .contains("内置")
        );
    }

    #[tokio::test]
    async fn default_cannot_be_deleted() {
        let pool = fresh().await;
        ensure_default(&pool).await.unwrap();
        assert!(remove(&pool, DEFAULT_PERSONA_ID).await.is_err());
    }

    #[tokio::test]
    async fn binding_upsert_overwrites_same_scope() {
        let pool = fresh().await;
        ensure_default(&pool).await.unwrap();
        create(&pool, &input("a")).await.unwrap();
        create(&pool, &input("b")).await.unwrap();
        upsert_binding(&pool, "a", "conversation", "panel:web", 5)
            .await
            .unwrap();
        let r = upsert_binding(&pool, "b", "conversation", "panel:web", 9)
            .await
            .unwrap();
        assert_eq!(r.persona_id, "b");
        assert_eq!(r.priority, 9);
        assert_eq!(list_bindings(&pool).await.unwrap().len(), 1);
        assert!(
            upsert_binding(&pool, "a", "bad-scope", "", 0)
                .await
                .is_err()
        );
    }
}
