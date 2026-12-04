//! 过滤规则：存库、加载、编辑。

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Rule {
    pub id: i64,
    pub kind: String,
    pub pattern: String,
    pub action: String,
    pub priority: i64,
    pub enabled: i64,
}

impl Rule {
    pub fn is_enabled(&self) -> bool {
        self.enabled != 0
    }

    pub fn is_include(&self) -> bool {
        self.action == "include"
    }
}

pub async fn load_enabled(pool: &SqlitePool) -> anyhow::Result<Vec<Rule>> {
    let rows = sqlx::query_as::<_, Rule>(
        "SELECT id, kind, pattern, action, priority, enabled
         FROM rules WHERE enabled = 1 ORDER BY priority DESC, id ASC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn list_all(pool: &SqlitePool) -> anyhow::Result<Vec<Rule>> {
    let rows = sqlx::query_as::<_, Rule>(
        "SELECT id, kind, pattern, action, priority, enabled FROM rules ORDER BY priority DESC, id ASC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// 新建规则前的校验：类型合法、pattern 非空、正则能编译、min_length 是整数。
pub fn validate(kind: &str, pattern: &str) -> Result<(), String> {
    let p = pattern.trim();
    if p.is_empty() {
        return Err("pattern 不能为空".into());
    }
    match kind {
        "keyword" | "mention" | "regex" | "min_length" => {}
        other => return Err(format!("未知规则类型: {other}")),
    }
    if kind == "regex" && regex::Regex::new(p).is_err() {
        return Err("正则无法编译".into());
    }
    if kind == "min_length" && p.parse::<usize>().is_err() {
        return Err("min_length 的 pattern 必须是整数".into());
    }
    Ok(())
}

pub async fn add(
    pool: &SqlitePool,
    kind: &str,
    pattern: &str,
    action: &str,
    priority: i64,
) -> anyhow::Result<i64> {
    if !matches!(kind, "keyword" | "regex" | "mention" | "min_length") {
        anyhow::bail!("未知规则类型: {kind}");
    }
    if !matches!(action, "include" | "exclude") {
        anyhow::bail!("未知动作: {action}");
    }
    let r = sqlx::query(
        "INSERT INTO rules (kind, pattern, action, priority, enabled) VALUES (?1, ?2, ?3, ?4, 1)",
    )
    .bind(kind)
    .bind(pattern)
    .bind(action)
    .bind(priority)
    .execute(pool)
    .await?;
    Ok(r.last_insert_rowid())
}

pub async fn set_enabled(pool: &SqlitePool, id: i64, enabled: bool) -> anyhow::Result<bool> {
    let r = sqlx::query("UPDATE rules SET enabled = ?1 WHERE id = ?2")
        .bind(if enabled { 1 } else { 0 })
        .bind(id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() > 0)
}

pub async fn remove(pool: &SqlitePool, id: i64) -> anyhow::Result<bool> {
    let r = sqlx::query("DELETE FROM rules WHERE id = ?1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() > 0)
}
