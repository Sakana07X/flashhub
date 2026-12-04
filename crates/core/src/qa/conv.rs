//! 问答上下文存取（conversations 表）。
use crate::llm::client::ChatTurn;
use sqlx::SqlitePool;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub async fn append(
    pool: &SqlitePool,
    conv_key: &str,
    role: &str,
    content: &str,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO conversations (conv_key, role, content, ts) VALUES (?1, ?2, ?3, ?4)")
        .bind(conv_key)
        .bind(role)
        .bind(content)
        .bind(now_ms())
        .execute(pool)
        .await?;
    Ok(())
}

/// 取最近 limit 条，按时间升序返回（可直接拼进 messages）。
pub async fn recent(
    pool: &SqlitePool,
    conv_key: &str,
    limit: usize,
) -> anyhow::Result<Vec<ChatTurn>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT role, content FROM conversations WHERE conv_key = ?1 ORDER BY id DESC LIMIT ?2",
    )
    .bind(conv_key)
    .bind(limit as i64)
    .fetch_all(pool)
    .await?;
    let mut turns: Vec<ChatTurn> = rows
        .into_iter()
        .map(|(role, content)| ChatTurn { role, content })
        .collect();
    turns.reverse();
    Ok(turns)
}

pub async fn clear(pool: &SqlitePool, conv_key: &str) -> anyhow::Result<u64> {
    let res = sqlx::query("DELETE FROM conversations WHERE conv_key = ?1")
        .bind(conv_key)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

/// 只保留最近 keep 条，其余删除，防止上下文无限增长。
pub async fn trim(pool: &SqlitePool, conv_key: &str, keep: i64) -> anyhow::Result<u64> {
    let res = sqlx::query(
        "DELETE FROM conversations WHERE conv_key = ?1 AND id NOT IN (
            SELECT id FROM conversations WHERE conv_key = ?1 ORDER BY id DESC LIMIT ?2
        )",
    )
    .bind(conv_key)
    .bind(keep.max(1))
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}
