//! 本地 SQLite 状态持久化（`wx-state.sqlite`）：WAL 增量游标与消息分片 `local_id` 游标。

use sqlx::{Row, SqlitePool};

use crate::wal::WalCursorState;

/// 初始化 `wx-state.sqlite` 表结构。
pub async fn init(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS wal_cursors (
            account TEXT NOT NULL,
            rel_path TEXT NOT NULL,
            last_frame INTEGER NOT NULL,
            last_csum1 INTEGER NOT NULL,
            last_csum2 INTEGER NOT NULL,
            salt1 INTEGER NOT NULL,
            salt2 INTEGER NOT NULL,
            db_mtime_ms INTEGER NOT NULL,
            PRIMARY KEY (account, rel_path)
        )",
    )
    .execute(pool)
    .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS msg_cursors (
            account TEXT NOT NULL,
            shard TEXT NOT NULL,
            last_local_id INTEGER NOT NULL,
            PRIMARY KEY (account, shard)
        )",
    )
    .execute(pool)
    .await?;

    Ok(())
}

/// 读取指定 `(account, rel_path)` 的 WAL 游标状态。
pub async fn load_wal_cursor(
    pool: &SqlitePool,
    account: &str,
    rel_path: &str,
) -> anyhow::Result<Option<WalCursorState>> {
    let row = sqlx::query(
        "SELECT last_frame, last_csum1, last_csum2, salt1, salt2, db_mtime_ms
         FROM wal_cursors
         WHERE account = ?1 AND rel_path = ?2",
    )
    .bind(account)
    .bind(rel_path)
    .fetch_optional(pool)
    .await?;

    let Some(r) = row else {
        return Ok(None);
    };

    Ok(Some(WalCursorState {
        last_frame: r.try_get::<i64, _>("last_frame")? as u32,
        last_csum1: r.try_get::<i64, _>("last_csum1")? as u32,
        last_csum2: r.try_get::<i64, _>("last_csum2")? as u32,
        salt1: r.try_get::<i64, _>("salt1")? as u32,
        salt2: r.try_get::<i64, _>("salt2")? as u32,
        db_mtime_ms: r.try_get::<i64, _>("db_mtime_ms")?,
    }))
}

/// 保存或更新 `(account, rel_path)` 的 WAL 游标状态。
pub async fn save_wal_cursor(
    pool: &SqlitePool,
    account: &str,
    rel_path: &str,
    cursor: &WalCursorState,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO wal_cursors
            (account, rel_path, last_frame, last_csum1, last_csum2, salt1, salt2, db_mtime_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(account, rel_path) DO UPDATE SET
            last_frame = excluded.last_frame,
            last_csum1 = excluded.last_csum1,
            last_csum2 = excluded.last_csum2,
            salt1 = excluded.salt1,
            salt2 = excluded.salt2,
            db_mtime_ms = excluded.db_mtime_ms",
    )
    .bind(account)
    .bind(rel_path)
    .bind(cursor.last_frame as i64)
    .bind(cursor.last_csum1 as i64)
    .bind(cursor.last_csum2 as i64)
    .bind(cursor.salt1 as i64)
    .bind(cursor.salt2 as i64)
    .bind(cursor.db_mtime_ms)
    .execute(pool)
    .await?;
    Ok(())
}

/// 读取 `(account, shard)` 已入队的最高 `local_id`。
pub async fn load_msg_cursor(
    pool: &SqlitePool,
    account: &str,
    shard: &str,
) -> anyhow::Result<Option<i64>> {
    let val = sqlx::query_scalar::<_, i64>(
        "SELECT last_local_id FROM msg_cursors WHERE account = ?1 AND shard = ?2",
    )
    .bind(account)
    .bind(shard)
    .fetch_optional(pool)
    .await?;
    Ok(val)
}

/// 更新 `(account, shard)` 已入队的最高 `local_id`。
pub async fn save_msg_cursor(
    pool: &SqlitePool,
    account: &str,
    shard: &str,
    last_local_id: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO msg_cursors (account, shard, last_local_id)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(account, shard) DO UPDATE SET
            last_local_id = excluded.last_local_id",
    )
    .bind(account)
    .bind(shard)
    .bind(last_local_id)
    .execute(pool)
    .await?;
    Ok(())
}
