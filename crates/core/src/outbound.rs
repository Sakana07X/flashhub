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
    pub msg_id: Option<i64>,
    pub created_at: i64,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 记录一次发送：成功记 sent 并落 OneBot 返回的 message_id，失败把错误写进 error。
pub async fn record(
    pool: &SqlitePool,
    kind: &str,
    target: &str,
    text: &str,
    outcome: Result<Option<i64>, String>,
) -> anyhow::Result<i64> {
    let (status, msg_id, error) = match outcome {
        Ok(id) => ("sent", id, None),
        Err(e) => ("failed", None, Some(e)),
    };
    let r = sqlx::query(
        "INSERT INTO outbound (kind, target, text, status, error, msg_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(kind)
    .bind(target)
    .bind(text)
    .bind(status)
    .bind(error)
    .bind(msg_id)
    .bind(now_ms())
    .execute(pool)
    .await?;
    Ok(r.last_insert_rowid())
}

pub async fn recent(pool: &SqlitePool, limit: i64) -> anyhow::Result<Vec<OutboundRow>> {
    let rows = sqlx::query_as::<_, OutboundRow>(
        "SELECT id, kind, target, text, status, error, msg_id, created_at \
         FROM outbound ORDER BY id DESC LIMIT ?1",
    )
    .bind(limit.clamp(1, 200))
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    #[test]
    fn clamp_range_is_sane() {
        for n in [-5_i64, 0, 1, 50, 199, 200, 9999] {
            let c = n.clamp(1, 200);
            assert!((1..=200).contains(&c));
        }
    }
}
