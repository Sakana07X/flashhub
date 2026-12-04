//! 采集端本地队列（Q5 outbox）。
//!
//! 采集端在把事件发往 `/api/ingest` 之前先落本地 SQLite：发送成功才删除，失败按
//! 1s → 5s → 30s → 5min 退避重试，第 10 次失败进死信；恢复后按 `external_id` 重放。
//! 服务端对同一 `external_id` 幂等（`INSERT OR IGNORE` + `message_id` 唯一约束），
//! 重放不会重复入库。队列只存原始事件 JSON，不存任何 token。

use sqlx::SqlitePool;

/// 退避阶梯（秒）。超过最后一档后保持 5 分钟。
pub const BACKOFF_SECS: [i64; 4] = [1, 5, 30, 300];
/// 第几次失败后进死信。
pub const MAX_ATTEMPTS: i64 = 10;
/// 队列体积上限（payload 合计）。
pub const MAX_BYTES: i64 = 50 * 1024 * 1024;
/// 保留时长（秒）。
pub const MAX_AGE_SECS: i64 = 7 * 24 * 3600;

/// 一条待重放事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingIngest {
    pub id: i64,
    pub external_id: String,
    pub payload_json: String,
    pub attempts: i64,
}

/// 一次失败后的去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedOutcome {
    /// 还在队列里，next_at 已推后。
    Pending,
    /// 达到上限，进死信。
    Dead,
}

/// 队列概况，用于客户端提示。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutboxStats {
    pub pending: i64,
    pub dead: i64,
}

/// 建表。采集端启动时调用一次，可重复调用。
pub async fn init(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS pending_ingest (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            external_id TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0,
            next_at INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            state TEXT NOT NULL DEFAULT 'pending'
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_pending_ingest_ext
         ON pending_ingest(external_id)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_pending_ingest_due
         ON pending_ingest(state, next_at)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// 入队。同一 external_id 只留一条；返回是否真的新增。
pub async fn enqueue(
    pool: &SqlitePool,
    external_id: &str,
    payload_json: &str,
    now_ms: i64,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "INSERT OR IGNORE INTO pending_ingest
            (external_id, payload_json, attempts, next_at, created_at, state)
         VALUES (?1, ?2, 0, ?3, ?3, 'pending')",
    )
    .bind(external_id)
    .bind(payload_json)
    .bind(now_ms)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() > 0)
}

/// 取到期的待发事件（按入队顺序）。
pub async fn due(pool: &SqlitePool, now_ms: i64, limit: i64) -> anyhow::Result<Vec<PendingIngest>> {
    let rows = sqlx::query_as::<_, (i64, String, String, i64)>(
        "SELECT id, external_id, payload_json, attempts
         FROM pending_ingest
         WHERE state = 'pending' AND next_at <= ?1
         ORDER BY id ASC
         LIMIT ?2",
    )
    .bind(now_ms)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, external_id, payload_json, attempts)| PendingIngest {
            id,
            external_id,
            payload_json,
            attempts,
        })
        .collect())
}

/// 发送成功后出队。
pub async fn mark_sent(pool: &SqlitePool, ids: &[i64]) -> anyhow::Result<u64> {
    let mut removed = 0;
    for id in ids {
        let r = sqlx::query("DELETE FROM pending_ingest WHERE id = ?1")
            .bind(id)
            .execute(pool)
            .await?;
        removed += r.rows_affected();
    }
    Ok(removed)
}

/// 发送失败：attempts + 1，按阶梯推后 next_at；满 10 次进死信。
pub async fn mark_failed(pool: &SqlitePool, id: i64, now_ms: i64) -> anyhow::Result<FailedOutcome> {
    let attempts: Option<i64> =
        sqlx::query_scalar("SELECT attempts FROM pending_ingest WHERE id = ?1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    let Some(prev) = attempts else {
        return Ok(FailedOutcome::Pending);
    };
    let next = prev + 1;
    if next >= MAX_ATTEMPTS {
        sqlx::query("UPDATE pending_ingest SET attempts = ?1, state = 'dead' WHERE id = ?2")
            .bind(next)
            .bind(id)
            .execute(pool)
            .await?;
        return Ok(FailedOutcome::Dead);
    }
    let idx = (next - 1).clamp(0, BACKOFF_SECS.len() as i64 - 1) as usize;
    let next_at = now_ms + BACKOFF_SECS[idx] * 1000;
    sqlx::query("UPDATE pending_ingest SET attempts = ?1, next_at = ?2 WHERE id = ?3")
        .bind(next)
        .bind(next_at)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(FailedOutcome::Pending)
}

/// 淘汰：先删超过 7 天的，再按体积从最旧删到 max_bytes 以下。
pub async fn evict(pool: &SqlitePool, now_ms: i64) -> anyhow::Result<u64> {
    evict_with_limit(pool, now_ms, MAX_BYTES).await
}

/// 与 evict 相同，体积上限可注入（测试用）。
pub async fn evict_with_limit(
    pool: &SqlitePool,
    now_ms: i64,
    max_bytes: i64,
) -> anyhow::Result<u64> {
    let cutoff = now_ms - MAX_AGE_SECS * 1000;
    let mut removed = sqlx::query("DELETE FROM pending_ingest WHERE created_at < ?1")
        .bind(cutoff)
        .execute(pool)
        .await?
        .rows_affected();

    loop {
        let total: i64 =
            sqlx::query_scalar("SELECT COALESCE(SUM(LENGTH(payload_json)), 0) FROM pending_ingest")
                .fetch_one(pool)
                .await?;
        if total <= max_bytes {
            break;
        }
        // 一次只淘汰最旧的一条，避免超限一点点就整批丢掉
        let r = sqlx::query(
            "DELETE FROM pending_ingest WHERE id =
                (SELECT id FROM pending_ingest ORDER BY id ASC LIMIT 1)",
        )
        .execute(pool)
        .await?;
        if r.rows_affected() == 0 {
            break;
        }
        removed += 1;
    }
    Ok(removed)
}

/// 队列概况。
pub async fn stats(pool: &SqlitePool) -> anyhow::Result<OutboxStats> {
    let pending: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM pending_ingest WHERE state = 'pending'")
            .fetch_one(pool)
            .await?;
    let dead: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_ingest WHERE state = 'dead'")
        .fetch_one(pool)
        .await?;
    Ok(OutboxStats { pending, dead })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store as db;

    async fn fresh() -> SqlitePool {
        // 并行测试必须各用各的库：Windows 的 SystemTime 精度只有 100ns，
        // 同一 tick 起两个测试会拿到同一个目录，互相把行删掉。
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "flashhub-outbox-{}-{}-{}",
            std::process::id(),
            seq,
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pool = db::open(&dir.join("t.sqlite")).await.expect("open");
        init(&pool).await.expect("init outbox");
        pool
    }

    const T0: i64 = 1_800_000_000_000;

    #[tokio::test]
    async fn enqueue_dedupes_external_id() {
        let pool = fresh().await;
        assert!(enqueue(&pool, "m1", "{\"a\":1}", T0).await.unwrap());
        assert!(!enqueue(&pool, "m1", "{\"a\":1}", T0).await.unwrap());
        assert_eq!(due(&pool, T0, 10).await.unwrap().len(), 1);
        let s = stats(&pool).await.unwrap();
        assert_eq!(s.pending, 1);
    }

    #[tokio::test]
    async fn backoff_ladder_then_dead_letter() {
        let pool = fresh().await;
        enqueue(&pool, "m1", "{}", T0).await.unwrap();
        let row = due(&pool, T0, 10).await.unwrap().remove(0);

        // 第一次失败 → 1s 后到期
        assert_eq!(
            mark_failed(&pool, row.id, T0).await.unwrap(),
            FailedOutcome::Pending
        );
        assert!(due(&pool, T0 + 999, 10).await.unwrap().is_empty());
        assert_eq!(due(&pool, T0 + 1000, 10).await.unwrap().len(), 1);

        // 一路失败到第 10 次
        let mut now = T0 + 1000;
        for n in 2..MAX_ATTEMPTS {
            let out = mark_failed(&pool, row.id, now).await.unwrap();
            assert_eq!(out, FailedOutcome::Pending, "第 {n} 次不应进死信");
            // 阶梯：5s, 30s, 5min, 5min...
            let wait = BACKOFF_SECS[((n - 1) as usize).min(BACKOFF_SECS.len() - 1)] * 1000;
            assert!(due(&pool, now + wait - 1, 10).await.unwrap().is_empty());
            now += wait;
            assert_eq!(due(&pool, now, 10).await.unwrap().len(), 1);
        }
        assert_eq!(
            mark_failed(&pool, row.id, now).await.unwrap(),
            FailedOutcome::Dead
        );
        assert!(due(&pool, now + 86_400_000, 10).await.unwrap().is_empty());
        let s = stats(&pool).await.unwrap();
        assert_eq!((s.pending, s.dead), (0, 1));
    }

    #[tokio::test]
    async fn evicts_expired_and_oversized() {
        let pool = fresh().await;
        let old = T0 - (MAX_AGE_SECS + 1) * 1000;
        sqlx::query(
            "INSERT INTO pending_ingest
                (external_id, payload_json, attempts, next_at, created_at, state)
             VALUES ('old', '{}', 0, ?1, ?1, 'pending')",
        )
        .bind(old)
        .execute(&pool)
        .await
        .unwrap();
        let aged = evict(&pool, T0).await.unwrap();
        assert_eq!(aged, 1, "过期行应删 1 条，实际 {aged}");

        enqueue(&pool, "a", &"x".repeat(80), T0).await.unwrap();
        enqueue(&pool, "b", &"x".repeat(80), T0).await.unwrap();
        // 上限 100 字节：删掉最旧一条（返回值为累计删除数，含上一步的过期行）
        let total = evict_with_limit(&pool, T0, 100).await.unwrap();
        assert_eq!(total, 1, "超限 160>100，应只淘汰最旧 1 条，实际 {total}");
        let rows = due(&pool, T0, 10).await.unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.external_id.as_str()).collect();
        assert_eq!(ids, vec!["b"], "应只剩最新的 b，实际 {ids:?}");
    }

    #[tokio::test]
    async fn sent_rows_leave_the_queue() {
        let pool = fresh().await;
        enqueue(&pool, "m1", "{}", T0).await.unwrap();
        let rows = due(&pool, T0, 10).await.unwrap();
        assert_eq!(rows.len(), 1, "入队后应能取到 1 条");
        assert_eq!(mark_sent(&pool, &[rows[0].id]).await.unwrap(), 1);
        assert!(due(&pool, T0, 10).await.unwrap().is_empty());
    }
}
