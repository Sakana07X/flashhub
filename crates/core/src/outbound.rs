//! 出站消息审计：推送与问答回复统一落一张表。

use sqlx::{FromRow, SqlitePool};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct OutboundRow {
    pub id: i64,
    pub kind: String,
    pub target: String,
    pub text: String,
    pub status: String,
    pub error: Option<String>,
    pub created_at: i64,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 记录一次发送：成功记 sent，失败把错误写进 error。
pub async fn record(
    pool: &SqlitePool,
    kind: &str,
    target: &str,
    text: &str,
    outcome: Result<(), &str>,
) -> anyhow::Result<i64> {
    let (status, error) = match outcome {
        Ok(()) => ("sent", None),
        Err(e) => ("failed", Some(e)),
    };
    let r = sqlx::query(
        "INSERT INTO outbound (kind, target, text, status, error, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )
    .bind(kind)
    .bind(target)
    .bind(text)
    .bind(status)
    .bind(error)
    .bind(now_ms())
    .execute(pool)
    .await?;
    Ok(r.last_insert_rowid())
}

pub async fn recent(pool: &SqlitePool, limit: i64) -> anyhow::Result<Vec<OutboundRow>> {
    let rows = sqlx::query_as::<_, OutboundRow>(
        "SELECT id, kind, target, text, status, error, created_at
         FROM outbound ORDER BY id DESC LIMIT ?1",
    )
    .bind(limit.clamp(1, 200))
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> SqlitePool {
        SqlitePool::connect_lazy("sqlite::memory:").unwrap()
    }

    #[test]
    fn clamp_limit_bounds() {
        // 只验证区间计算，避免无 Tokio 上下文时连库。
        assert_eq!(recent_limit(0), 1);
        assert_eq!(recent_limit(1000), 200);
        assert_eq!(recent_limit(30), 30);
        let _ = db();
    }
}

fn recent_limit(v: i64) -> i64 {
    v.clamp(1, 200)
}
