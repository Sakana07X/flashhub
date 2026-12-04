//! 消息来源登记与订阅状态。
//!
//! 首次见到的群/私聊以 pending 登记，用户确认后才进入完整管线。

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Group,
    Private,
}

impl Scope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Scope::Group => "group",
            Scope::Private => "private",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceStatus {
    Pending,
    Enabled,
    Ignored,
}

impl SourceStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SourceStatus::Pending => "pending",
            SourceStatus::Enabled => "enabled",
            SourceStatus::Ignored => "ignored",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(SourceStatus::Pending),
            "enabled" => Some(SourceStatus::Enabled),
            "ignored" => Some(SourceStatus::Ignored),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Source {
    pub id: i64,
    pub platform: String,
    pub scope: String,
    pub external_id: String,
    pub name: Option<String>,
    pub status: String,
    pub last_seen_at: i64,
    pub message_count: i64,
    pub preview: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SourceTouch<'a> {
    pub platform: &'a str,
    pub scope: Scope,
    pub external_id: &'a str,
    pub name: Option<&'a str>,
    pub preview: Option<&'a str>,
    pub ts: i64,
}

/// 登记或更新来源，返回其当前状态。
pub async fn touch(pool: &SqlitePool, t: &SourceTouch<'_>) -> anyhow::Result<SourceStatus> {
    sqlx::query(
        "INSERT INTO sources (platform, scope, external_id, name, status, last_seen_at, message_count, preview)
         VALUES (?1, ?2, ?3, ?4, 'pending', ?5, 1, ?6)
         ON CONFLICT (platform, scope, external_id) DO UPDATE SET
             name          = COALESCE(excluded.name, sources.name),
             last_seen_at  = excluded.last_seen_at,
             message_count = sources.message_count + 1,
             preview       = COALESCE(excluded.preview, sources.preview)",
    )
    .bind(t.platform)
    .bind(t.scope.as_str())
    .bind(t.external_id)
    .bind(t.name)
    .bind(t.ts)
    .bind(t.preview)
    .execute(pool)
    .await?;

    let status: (String,) = sqlx::query_as(
        "SELECT status FROM sources WHERE platform = ?1 AND scope = ?2 AND external_id = ?3",
    )
    .bind(t.platform)
    .bind(t.scope.as_str())
    .bind(t.external_id)
    .fetch_one(pool)
    .await?;

    Ok(SourceStatus::parse(&status.0).unwrap_or(SourceStatus::Pending))
}

pub async fn list(pool: &SqlitePool, status: Option<SourceStatus>) -> anyhow::Result<Vec<Source>> {
    let rows: Vec<Source> = match status {
        Some(s) => {
            sqlx::query_as::<_, Source>(
                "SELECT id, platform, scope, external_id, name, status, last_seen_at, message_count, preview
                 FROM sources WHERE status = ?1 ORDER BY last_seen_at DESC",
            )
            .bind(s.as_str())
            .fetch_all(pool)
            .await?
        }
        None => {
            sqlx::query_as::<_, Source>(
                "SELECT id, platform, scope, external_id, name, status, last_seen_at, message_count, preview
                 FROM sources ORDER BY status = 'pending' DESC, last_seen_at DESC",
            )
            .fetch_all(pool)
            .await?
        }
    };
    Ok(rows)
}

pub async fn set_status(pool: &SqlitePool, id: i64, status: SourceStatus) -> anyhow::Result<bool> {
    let r = sqlx::query("UPDATE sources SET status = ?1 WHERE id = ?2")
        .bind(status.as_str())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() > 0)
}

pub async fn preload_enabled(
    pool: &SqlitePool,
    platform: &str,
    external_ids: &[String],
) -> anyhow::Result<u64> {
    let mut n = 0;
    for id in external_ids {
        let r = sqlx::query(
            "INSERT INTO sources (platform, scope, external_id, status, last_seen_at, message_count)
             VALUES (?1, 'group', ?2, 'enabled', 0, 0)
             ON CONFLICT (platform, scope, external_id) DO UPDATE SET status = 'enabled'",
        )
        .bind(platform)
        .bind(id)
        .execute(pool)
        .await?;
        n += r.rows_affected();
    }
    Ok(n)
}
