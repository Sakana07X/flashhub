//! 微信 `message_*.db` 动态 Schema 发现、指纹计算与增量消息查询。

pub mod contact;

use std::collections::HashMap;
use std::path::Path;

use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteRow};
use sqlx::{AssertSqlSafe, Row};

pub use contact::{ContactBook, load_contact_book, md5_hex};

use contact::is_safe_sql_ident;

/// 单个 `Msg_<md5>` 分片表的动态列映射与 schema 指纹。
#[derive(Debug, Clone)]
pub struct MsgTableSchema {
    pub table_name: String,
    pub shard_md5: String,
    pub schema_hash: String,
    pub schema_partial: bool,
    pub col_local_id: String,
    pub col_server_id: Option<String>,
    pub col_create_time: String,
    pub col_local_type: String,
    pub col_message_content: Option<String>,
    pub col_compress_content: Option<String>,
    pub col_packed_info: Option<String>,
    pub col_real_sender_id: Option<String>,
}

/// 从 `Msg_<md5>` 读出的原始行记录。
#[derive(Debug, Clone)]
pub struct RawMsgRow {
    pub local_id: i64,
    pub server_id: Option<i64>,
    pub create_time: i64,
    pub local_type: i64,
    pub message_content: Vec<u8>,
    pub compress_content: Vec<u8>,
    pub packed_info: Vec<u8>,
    pub real_sender_id: Option<i64>,
}

/// 一个明文 `message_*.db` 的探测结果（含全部 `Msg_<md5>` 分片与 `Name2Id` 映射）。
#[derive(Debug, Default)]
pub struct MessageDbInspect {
    pub tables: Vec<MsgTableSchema>,
    pub name2id: HashMap<i64, String>,
    pub md5_to_username: HashMap<String, String>,
    pub schema_ok: bool,
    pub schema_partial: bool,
}

fn read_bytes_col(row: &SqliteRow, col: &str) -> Vec<u8> {
    if let Ok(Some(bytes)) = row.try_get::<Option<Vec<u8>>, _>(col) {
        return bytes;
    }
    if let Ok(Some(text)) = row.try_get::<Option<String>, _>(col) {
        return text.into_bytes();
    }
    Vec::new()
}

/// 计算归一化列名的 SHA-256 指纹。
pub fn compute_schema_hash(col_names: &[String]) -> String {
    let mut normalized: Vec<String> = col_names.iter().map(|s| s.to_ascii_lowercase()).collect();
    normalized.sort();
    let joined = normalized.join(",");
    let digest = Sha256::digest(joined.as_bytes());
    hex::encode(digest)
}

async fn open_ro_pool(path: &Path) -> anyhow::Result<sqlx::SqlitePool> {
    let opts = SqliteConnectOptions::new().filename(path).read_only(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    Ok(pool)
}

/// 检查明文 `message_*.db` 内的 `Msg_<md5>` 表结构与 `Name2Id` 映射。
pub async fn inspect_message_db(plain_db: &Path) -> anyhow::Result<MessageDbInspect> {
    let pool = open_ro_pool(plain_db).await?;
    let res = inspect_pool(&pool).await;
    pool.close().await;
    res
}

async fn inspect_pool(pool: &sqlx::SqlitePool) -> anyhow::Result<MessageDbInspect> {
    let mut out = MessageDbInspect::default();

    // 1. 加载 Name2Id（若存在）
    let has_name2id: Option<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type='table' AND LOWER(name) = 'name2id' LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    if let Some(table) = has_name2id
        && is_safe_sql_ident(&table)
    {
        let pragma = format!("PRAGMA table_info(\"{table}\")");
        let cols = sqlx::query(AssertSqlSafe(pragma)).fetch_all(pool).await?;
        let mut user_col = None;
        for c in cols {
            if let Ok(name) = c.try_get::<String, _>("name")
                && is_safe_sql_ident(&name)
                && matches!(name.to_ascii_lowercase().as_str(), "user_name" | "username")
            {
                user_col = Some(name);
                break;
            }
        }
        if let Some(ucol) = user_col {
            let sql = format!("SELECT rowid AS rid, \"{ucol}\" AS uname FROM \"{table}\"");
            if let Ok(rows) = sqlx::query(AssertSqlSafe(sql)).fetch_all(pool).await {
                for r in rows {
                    if let (Ok(rid), Ok(Some(uname))) = (
                        r.try_get::<i64, _>("rid"),
                        r.try_get::<Option<String>, _>("uname"),
                    ) {
                        let trimmed = uname.trim().to_string();
                        if !trimmed.is_empty() {
                            out.md5_to_username
                                .insert(md5_hex(&trimmed), trimmed.clone());
                            out.name2id.insert(rid, trimmed);
                        }
                    }
                }
            }
        }
    }

    // 2. 发现 Msg_<md5> 表
    let table_names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'Msg\\_%' ESCAPE '\\' ORDER BY name ASC",
    )
    .fetch_all(pool)
    .await?;

    for table in table_names {
        if !is_safe_sql_ident(&table) {
            continue;
        }
        let shard_md5 = table
            .strip_prefix("Msg_")
            .unwrap_or(&table)
            .to_ascii_lowercase();
        let pragma = format!("PRAGMA table_info(\"{table}\")");
        let cols_rows = sqlx::query(AssertSqlSafe(pragma)).fetch_all(pool).await?;
        let mut raw_cols = Vec::new();
        let mut lower_map: HashMap<String, String> = HashMap::new();
        for r in cols_rows {
            if let Ok(name) = r.try_get::<String, _>("name")
                && is_safe_sql_ident(&name)
            {
                lower_map.insert(name.to_ascii_lowercase(), name.clone());
                raw_cols.push(name);
            }
        }
        if raw_cols.is_empty() {
            continue;
        }
        let schema_hash = compute_schema_hash(&raw_cols);

        let col_local_id = lower_map
            .get("local_id")
            .or_else(|| lower_map.get("localid"))
            .cloned();
        let col_create_time = lower_map
            .get("create_time")
            .or_else(|| lower_map.get("createtime"))
            .cloned();
        let col_local_type = lower_map
            .get("local_type")
            .or_else(|| lower_map.get("type"))
            .cloned();
        let col_message_content = lower_map
            .get("message_content")
            .or_else(|| lower_map.get("strcontent"))
            .cloned();
        let col_compress_content = lower_map.get("compress_content").cloned();

        let (Some(col_local_id), Some(col_create_time), Some(col_local_type)) =
            (col_local_id, col_create_time, col_local_type)
        else {
            out.schema_partial = true;
            continue;
        };
        if col_message_content.is_none() && col_compress_content.is_none() {
            out.schema_partial = true;
            continue;
        }

        let col_server_id = lower_map
            .get("server_id")
            .or_else(|| lower_map.get("msgsvrid"))
            .cloned();
        let col_packed_info = lower_map
            .get("packed_info")
            .or_else(|| lower_map.get("packed_info_data"))
            .cloned();
        let col_real_sender_id = lower_map.get("real_sender_id").cloned();

        let partial =
            col_server_id.is_none() || col_packed_info.is_none() || col_real_sender_id.is_none();
        if partial {
            out.schema_partial = true;
        }

        out.tables.push(MsgTableSchema {
            table_name: table,
            shard_md5,
            schema_hash,
            schema_partial: partial,
            col_local_id,
            col_server_id,
            col_create_time,
            col_local_type,
            col_message_content,
            col_compress_content,
            col_packed_info,
            col_real_sender_id,
        });
    }

    out.schema_ok = !out.tables.is_empty();
    Ok(out)
}

/// 根据 `backfill_hours` 计算首次启动某分片的初始 `last_local_id` 游标起点。
pub async fn compute_initial_cursor(
    plain_db: &Path,
    schema: &MsgTableSchema,
    cutoff_unix_sec: i64,
    backfill_hours: u32,
) -> anyhow::Result<i64> {
    if !is_safe_sql_ident(&schema.table_name) {
        anyhow::bail!("非法表名");
    }
    let pool = open_ro_pool(plain_db).await?;
    let res = if backfill_hours == 0 {
        let sql = format!(
            "SELECT COALESCE(MAX(\"{}\"), 0) FROM \"{}\"",
            schema.col_local_id, schema.table_name
        );
        sqlx::query_scalar::<_, i64>(AssertSqlSafe(sql))
            .fetch_one(&pool)
            .await
    } else {
        let sql = format!(
            "SELECT COALESCE(MAX(\"{}\"), 0) FROM \"{}\" WHERE \"{}\" < ?1",
            schema.col_local_id, schema.table_name, schema.col_create_time
        );
        sqlx::query_scalar::<_, i64>(AssertSqlSafe(sql))
            .bind(cutoff_unix_sec)
            .fetch_one(&pool)
            .await
    };
    pool.close().await;
    Ok(res?)
}

/// 读取 `local_id > after_local_id` 的增量消息（按 `local_id` 升序，每批最多 `limit` 条）。
pub async fn fetch_messages_after(
    plain_db: &Path,
    schema: &MsgTableSchema,
    after_local_id: i64,
    limit: i64,
) -> anyhow::Result<Vec<RawMsgRow>> {
    if !is_safe_sql_ident(&schema.table_name) {
        anyhow::bail!("非法表名");
    }
    let pool = open_ro_pool(plain_db).await?;

    let mut select = vec![
        format!("\"{}\" AS local_id", schema.col_local_id),
        format!("\"{}\" AS create_time", schema.col_create_time),
        format!("\"{}\" AS local_type", schema.col_local_type),
    ];
    if let Some(c) = &schema.col_server_id {
        select.push(format!("\"{c}\" AS server_id"));
    }
    if let Some(c) = &schema.col_message_content {
        select.push(format!("\"{c}\" AS message_content"));
    }
    if let Some(c) = &schema.col_compress_content {
        select.push(format!("\"{c}\" AS compress_content"));
    }
    if let Some(c) = &schema.col_packed_info {
        select.push(format!("\"{c}\" AS packed_info"));
    }
    if let Some(c) = &schema.col_real_sender_id {
        select.push(format!("\"{c}\" AS real_sender_id"));
    }

    let sql = format!(
        "SELECT {} FROM \"{}\" WHERE \"{}\" > ?1 ORDER BY \"{}\" ASC LIMIT ?2",
        select.join(", "),
        schema.table_name,
        schema.col_local_id,
        schema.col_local_id
    );

    let rows_res = sqlx::query(AssertSqlSafe(sql))
        .bind(after_local_id)
        .bind(limit)
        .fetch_all(&pool)
        .await;
    pool.close().await;

    let rows = rows_res?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let local_id = r.try_get::<i64, _>("local_id")?;
        let create_time = r.try_get::<i64, _>("create_time")?;
        let local_type = r.try_get::<i64, _>("local_type")?;
        let server_id = if schema.col_server_id.is_some() {
            r.try_get::<Option<i64>, _>("server_id").ok().flatten()
        } else {
            None
        };
        let message_content = if schema.col_message_content.is_some() {
            read_bytes_col(&r, "message_content")
        } else {
            Vec::new()
        };
        let compress_content = if schema.col_compress_content.is_some() {
            read_bytes_col(&r, "compress_content")
        } else {
            Vec::new()
        };
        let packed_info = if schema.col_packed_info.is_some() {
            read_bytes_col(&r, "packed_info")
        } else {
            Vec::new()
        };
        let real_sender_id = if schema.col_real_sender_id.is_some() {
            r.try_get::<Option<i64>, _>("real_sender_id").ok().flatten()
        } else {
            None
        };

        out.push(RawMsgRow {
            local_id,
            server_id,
            create_time,
            local_type,
            message_content,
            compress_content,
            packed_info,
            real_sender_id,
        });
    }
    Ok(out)
}
