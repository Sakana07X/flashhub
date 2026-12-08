//! 只读解析解密后的 `contact.db`，构建 `username -> display_name` 与 `md5(username) -> username` 映射。

use std::collections::HashMap;
use std::path::Path;

use md5::{Digest, Md5};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{AssertSqlSafe, Row};

/// 联系人与群聊名称缓存（仅驻留内存）。
#[derive(Debug, Clone, Default)]
pub struct ContactBook {
    pub names: HashMap<String, String>,
    pub md5_to_username: HashMap<String, String>,
}

impl ContactBook {
    pub fn display_name(&self, username: &str) -> Option<&str> {
        self.names.get(username).map(String::as_str)
    }

    pub fn resolve_md5(&self, md5_hex: &str) -> Option<&str> {
        self.md5_to_username
            .get(&md5_hex.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn register_username(&mut self, username: &str) {
        let trimmed = username.trim();
        if trimmed.is_empty() {
            return;
        }
        let hash = md5_hex(trimmed);
        self.md5_to_username
            .entry(hash)
            .or_insert_with(|| trimmed.to_string());
    }
}

pub fn md5_hex(input: &str) -> String {
    let digest = Md5::digest(input.as_bytes());
    hex::encode(digest)
}

pub(crate) fn is_safe_sql_ident(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// 从已解密的 `contact.db` 只读加载联系人备注与昵称（备注名优先于昵称）。
pub async fn load_contact_book(plain_contact_db: &Path) -> anyhow::Result<ContactBook> {
    if !plain_contact_db.is_file() {
        return Ok(ContactBook::default());
    }
    let opts = SqliteConnectOptions::new()
        .filename(plain_contact_db)
        .read_only(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;

    let result = load_from_pool(&pool).await;
    pool.close().await;
    result
}

async fn load_from_pool(pool: &sqlx::SqlitePool) -> anyhow::Result<ContactBook> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type='table' AND LOWER(name) IN ('contact', 'stranger')",
    )
    .fetch_all(pool)
    .await?;

    let mut book = ContactBook::default();
    for table in tables {
        if !is_safe_sql_ident(&table) {
            continue;
        }
        let pragma_sql = format!("PRAGMA table_info(\"{table}\")");
        let cols_rows = sqlx::query(AssertSqlSafe(pragma_sql))
            .fetch_all(pool)
            .await?;
        let mut col_map: HashMap<String, String> = HashMap::new();
        for r in cols_rows {
            if let Ok(name) = r.try_get::<String, _>("name")
                && is_safe_sql_ident(&name)
            {
                col_map.insert(name.to_ascii_lowercase(), name);
            }
        }
        let Some(user_col) = col_map.get("username").cloned() else {
            continue;
        };
        let remark_col = col_map.get("remark").cloned();
        let nick_col = col_map
            .get("nick_name")
            .or_else(|| col_map.get("nickname"))
            .cloned();
        let alias_col = col_map.get("alias").cloned();

        let mut select_cols = vec![format!("\"{user_col}\" AS username")];
        if let Some(c) = &remark_col {
            select_cols.push(format!("\"{c}\" AS remark"));
        }
        if let Some(c) = &nick_col {
            select_cols.push(format!("\"{c}\" AS nick_name"));
        }
        if let Some(c) = &alias_col {
            select_cols.push(format!("\"{c}\" AS alias"));
        }

        let query_sql = format!("SELECT {} FROM \"{table}\"", select_cols.join(", "));
        let rows = sqlx::query(AssertSqlSafe(query_sql))
            .fetch_all(pool)
            .await?;
        for r in rows {
            let username = r
                .try_get::<Option<String>, _>("username")
                .ok()
                .flatten()
                .unwrap_or_default()
                .trim()
                .to_string();
            if username.is_empty() {
                continue;
            }
            book.register_username(&username);

            let remark = if remark_col.is_some() {
                r.try_get::<Option<String>, _>("remark")
                    .ok()
                    .flatten()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            let nick = if nick_col.is_some() {
                r.try_get::<Option<String>, _>("nick_name")
                    .ok()
                    .flatten()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            let alias = if alias_col.is_some() {
                r.try_get::<Option<String>, _>("alias")
                    .ok()
                    .flatten()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            };

            if let Some(display) = remark.or(nick).or(alias) {
                // `contact` 表的记录优先于 `stranger` 覆盖
                if table.eq_ignore_ascii_case("contact") || !book.names.contains_key(&username) {
                    book.names.insert(username, display);
                }
            }
        }
    }

    Ok(book)
}
