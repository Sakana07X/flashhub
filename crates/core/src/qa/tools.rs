//! 问答阶段只读工具集：检索已入库消息、来源列表与重要消息摘要。
//!
//! 所有查询均为参数化只读 `SELECT`，绝不修改数据库、绝不触发发送或暴露敏感配置。

use crate::llm::client::ToolDef;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_TEXT_CHARS: usize = 300;
const MAX_OUTPUT_CHARS: usize = 6000;
const HOURS_MIN: i64 = 1;
const HOURS_MAX: i64 = 720;
const HOUR_MS: i64 = 3_600_000;

/// 内置只读工具定义列表。
pub fn definitions() -> Vec<ToolDef> {
    vec![
        ToolDef::function(
            "search_messages",
            "按关键词、群号、群名与最近小时数检索已入库的群/私聊消息（只读，按时间倒序）。",
            json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "可选关键词，用于匹配消息正文"
                    },
                    "group_id": {
                        "type": "string",
                        "description": "可选群号或会话 ID（精确匹配）"
                    },
                    "group_name": {
                        "type": "string",
                        "description": "可选群名关键词（模糊匹配）"
                    },
                    "hours_ago": {
                        "type": "integer",
                        "description": "可选，检索最近 N 小时内的消息（范围 1..=720，按 UTC 时间计算）"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "可选返回条数上限（默认 15，范围 1..=30）"
                    }
                }
            }),
        ),
        ToolDef::function(
            "list_sources",
            "列出已登记的群聊与私聊消息来源（含名称、状态、消息数与最近活跃 UTC 时间）。",
            json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": ["enabled", "pending", "ignored", "all"],
                        "description": "过滤来源状态，默认 enabled"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "可选返回条数上限（默认 30，范围 1..=100）"
                    }
                }
            }),
        ),
        ToolDef::function(
            "list_important",
            "查询最近被判定为重要的消息摘要、建议动作与截止时间。",
            json!({
                "type": "object",
                "properties": {
                    "hours_ago": {
                        "type": "integer",
                        "description": "可选，仅查最近 N 小时内的消息（范围 1..=720，按 UTC 时间计算）"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "可选返回条数上限（默认 10，范围 1..=20）"
                    }
                }
            }),
        ),
    ]
}

/// 按角色卡 `persona.tools` 三态过滤可用工具：
/// - `None`：全部内置只读工具可用；
/// - `Some([])`：禁用全部工具；
/// - `Some(list)`：仅保留白名单中的内置工具，未知名记录 warn 并忽略。
pub fn definitions_for_persona(persona_tools: Option<&[String]>) -> Vec<ToolDef> {
    let all = definitions();
    let Some(whitelist) = persona_tools else {
        return all;
    };
    if whitelist.is_empty() {
        return Vec::new();
    }
    let known: HashSet<&str> = all.iter().map(|d| d.function.name.as_str()).collect();
    let mut allowed: HashSet<&str> = HashSet::new();
    for raw in whitelist {
        let name = raw.trim();
        if known.contains(name) {
            allowed.insert(name);
        } else {
            tracing::warn!(tool = %name, "角色卡 tools 白名单包含未知工具名，已忽略");
        }
    }
    all.into_iter()
        .filter(|d| allowed.contains(d.function.name.as_str()))
        .collect()
}

/// 执行只读工具，始终返回结构化 JSON 字符串，绝不 panic。
pub async fn execute(pool: &SqlitePool, name: &str, arguments: &str) -> String {
    execute_at(pool, name, arguments, now_utc_ms()).await
}

pub(crate) async fn execute_at(
    pool: &SqlitePool,
    name: &str,
    arguments: &str,
    now_ms: i64,
) -> String {
    let raw_args = if arguments.trim().is_empty() {
        "{}"
    } else {
        arguments
    };
    let result = match name {
        "search_messages" => run_search_messages(pool, raw_args, now_ms).await,
        "list_sources" => run_list_sources(pool, raw_args).await,
        "list_important" => run_list_important(pool, raw_args, now_ms).await,
        _ => Err(format!("未知工具: {name}")),
    };
    match result {
        Ok(s) => s,
        Err(msg) => json!({ "error": msg }).to_string(),
    }
}

/// 读取一列并转换为目标类型；列名缺失或类型不符时返回可读错误，避免请求路径 panic。
fn column<'r, T>(row: &'r sqlx::sqlite::SqliteRow, name: &str) -> Result<T, String>
where
    T: sqlx::Decode<'r, Sqlite> + sqlx::Type<Sqlite>,
{
    row.try_get::<T, _>(name)
        .map_err(|e| format!("读取字段 {name} 失败: {e}"))
}

#[derive(Debug, Default, Deserialize)]
struct SearchMessagesArgs {
    query: Option<String>,
    group_id: Option<String>,
    group_name: Option<String>,
    hours_ago: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Serialize)]
struct MessageItem {
    ts_utc: String,
    ts: i64,
    group_id: String,
    group_name: Option<String>,
    sender_name: Option<String>,
    text: String,
}

async fn run_search_messages(
    pool: &SqlitePool,
    raw_args: &str,
    now_ms: i64,
) -> Result<String, String> {
    let args: SearchMessagesArgs =
        serde_json::from_str(raw_args).map_err(|e| format!("参数 JSON 解析失败: {e}"))?;
    let query = clean_opt(args.query);
    let group_id = clean_opt(args.group_id);
    let group_name = clean_opt(args.group_name);
    let since_ts = args
        .hours_ago
        .map(|h| now_ms.saturating_sub(h.clamp(HOURS_MIN, HOURS_MAX) * HOUR_MS));
    let limit = args.limit.unwrap_or(15).clamp(1, 30);

    let rows = match query.as_deref() {
        Some(q) if q.chars().count() >= 3 => {
            match query_messages_fts(
                pool,
                q,
                group_id.as_deref(),
                group_name.as_deref(),
                since_ts,
                limit,
            )
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    tracing::debug!(error = %e, "FTS5 查询失败，降级到 LIKE");
                    query_messages_like(
                        pool,
                        Some(q),
                        group_id.as_deref(),
                        group_name.as_deref(),
                        since_ts,
                        limit,
                    )
                    .await
                    .map_err(|e| format!("查询消息失败: {e}"))?
                }
            }
        }
        other => query_messages_like(
            pool,
            other,
            group_id.as_deref(),
            group_name.as_deref(),
            since_ts,
            limit,
        )
        .await
        .map_err(|e| format!("查询消息失败: {e}"))?,
    };

    let items: Vec<MessageItem> = rows
        .into_iter()
        .map(|r| -> Result<MessageItem, String> {
            let ts: i64 = column(&r, "ts")?;
            let sender_name: Option<String> = column(&r, "sender_name")?;
            let sender_id: String = column(&r, "sender_id")?;
            let text: String = column(&r, "text")?;
            Ok(MessageItem {
                ts_utc: format_utc_ms(ts),
                ts,
                group_id: column(&r, "group_id")?,
                group_name: column(&r, "group_name")?,
                sender_name: sender_name
                    .filter(|s| !s.trim().is_empty())
                    .or(Some(sender_id)),
                text: truncate_chars(&text, MAX_TEXT_CHARS),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    serialize_with_cap(&items)
}

async fn query_messages_fts(
    pool: &SqlitePool,
    q: &str,
    group_id: Option<&str>,
    group_name: Option<&str>,
    since_ts: Option<i64>,
    limit: i64,
) -> Result<Vec<sqlx::sqlite::SqliteRow>, sqlx::Error> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
        "SELECT m.ts, m.group_id, m.group_name, m.sender_name, m.sender_id, m.text \
         FROM messages_fts f \
         JOIN messages m ON m.id = f.rowid \
         WHERE messages_fts MATCH ",
    );
    qb.push_bind(escape_fts_phrase(q));
    push_message_filters(&mut qb, group_id, group_name, since_ts);
    qb.push(" ORDER BY m.ts DESC LIMIT ");
    qb.push_bind(limit);
    qb.build().fetch_all(pool).await
}

async fn query_messages_like(
    pool: &SqlitePool,
    q: Option<&str>,
    group_id: Option<&str>,
    group_name: Option<&str>,
    since_ts: Option<i64>,
    limit: i64,
) -> Result<Vec<sqlx::sqlite::SqliteRow>, sqlx::Error> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
        "SELECT m.ts, m.group_id, m.group_name, m.sender_name, m.sender_id, m.text \
         FROM messages m WHERE 1 = 1",
    );
    if let Some(kw) = q {
        qb.push(" AND m.text LIKE ");
        qb.push_bind(like_pattern(kw));
        qb.push(r" ESCAPE '\'");
    }
    push_message_filters(&mut qb, group_id, group_name, since_ts);
    qb.push(" ORDER BY m.ts DESC LIMIT ");
    qb.push_bind(limit);
    qb.build().fetch_all(pool).await
}

fn push_message_filters(
    qb: &mut QueryBuilder<Sqlite>,
    group_id: Option<&str>,
    group_name: Option<&str>,
    since_ts: Option<i64>,
) {
    if let Some(gid) = group_id {
        qb.push(" AND m.group_id = ");
        qb.push_bind(gid.to_string());
    }
    if let Some(gname) = group_name {
        qb.push(" AND m.group_name LIKE ");
        qb.push_bind(like_pattern(gname));
        qb.push(r" ESCAPE '\'");
    }
    if let Some(since) = since_ts {
        qb.push(" AND m.ts >= ");
        qb.push_bind(since);
    }
}

#[derive(Debug, Default, Deserialize)]
struct ListSourcesArgs {
    status: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Serialize)]
struct SourceItem {
    platform: String,
    scope: String,
    external_id: String,
    name: Option<String>,
    status: String,
    message_count: i64,
    last_seen_at: i64,
    last_seen_utc: String,
}

async fn run_list_sources(pool: &SqlitePool, raw_args: &str) -> Result<String, String> {
    let args: ListSourcesArgs =
        serde_json::from_str(raw_args).map_err(|e| format!("参数 JSON 解析失败: {e}"))?;
    let status = clean_opt(args.status).unwrap_or_else(|| "enabled".to_string());
    if !matches!(status.as_str(), "enabled" | "pending" | "ignored" | "all") {
        return Err(format!(
            "无效 status: {status}，可选值为 enabled / pending / ignored / all"
        ));
    }
    let limit = args.limit.unwrap_or(30).clamp(1, 100);

    let rows = if status == "all" {
        sqlx::query(
            "SELECT platform, scope, external_id, name, status, message_count, last_seen_at \
             FROM sources ORDER BY last_seen_at DESC, id DESC LIMIT ?1",
        )
        .bind(limit)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query(
            "SELECT platform, scope, external_id, name, status, message_count, last_seen_at \
             FROM sources WHERE status = ?1 ORDER BY last_seen_at DESC, id DESC LIMIT ?2",
        )
        .bind(&status)
        .bind(limit)
        .fetch_all(pool)
        .await
    }
    .map_err(|e| format!("查询来源失败: {e}"))?;

    let items: Vec<SourceItem> = rows
        .into_iter()
        .map(|r| -> Result<SourceItem, String> {
            let last_seen_at: i64 = column(&r, "last_seen_at")?;
            Ok(SourceItem {
                platform: column(&r, "platform")?,
                scope: column(&r, "scope")?,
                external_id: column(&r, "external_id")?,
                name: column(&r, "name")?,
                status: column(&r, "status")?,
                message_count: column(&r, "message_count")?,
                last_seen_at,
                last_seen_utc: format_utc_ms(last_seen_at),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    serialize_with_cap(&items)
}

#[derive(Debug, Default, Deserialize)]
struct ListImportantArgs {
    hours_ago: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Serialize)]
struct ImportantItem {
    score: f64,
    category: String,
    summary: String,
    action: Option<String>,
    deadline: Option<String>,
    group_name: Option<String>,
    sender_name: Option<String>,
    ts: i64,
    ts_utc: String,
}

async fn run_list_important(
    pool: &SqlitePool,
    raw_args: &str,
    now_ms: i64,
) -> Result<String, String> {
    let args: ListImportantArgs =
        serde_json::from_str(raw_args).map_err(|e| format!("参数 JSON 解析失败: {e}"))?;
    let since_ts = args
        .hours_ago
        .map(|h| now_ms.saturating_sub(h.clamp(HOURS_MIN, HOURS_MAX) * HOUR_MS));
    let limit = args.limit.unwrap_or(10).clamp(1, 20);

    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
        "SELECT i.score, i.category, i.summary, i.action, i.deadline, \
                m.group_name, m.sender_name, m.sender_id, m.ts \
         FROM important i \
         JOIN messages m ON m.id = i.message_id",
    );
    if let Some(since) = since_ts {
        qb.push(" WHERE m.ts >= ");
        qb.push_bind(since);
    }
    qb.push(" ORDER BY m.ts DESC, i.created_at DESC LIMIT ");
    qb.push_bind(limit);

    let rows = qb
        .build()
        .fetch_all(pool)
        .await
        .map_err(|e| format!("查询重要消息失败: {e}"))?;

    let items: Vec<ImportantItem> = rows
        .into_iter()
        .map(|r| -> Result<ImportantItem, String> {
            let ts: i64 = column(&r, "ts")?;
            let sender_name: Option<String> = column(&r, "sender_name")?;
            let sender_id: String = column(&r, "sender_id")?;
            Ok(ImportantItem {
                score: column(&r, "score")?,
                category: column(&r, "category")?,
                summary: column(&r, "summary")?,
                action: column(&r, "action")?,
                deadline: column(&r, "deadline")?,
                group_name: column(&r, "group_name")?,
                sender_name: sender_name
                    .filter(|s| !s.trim().is_empty())
                    .or(Some(sender_id)),
                ts,
                ts_utc: format_utc_ms(ts),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    serialize_with_cap(&items)
}

/// 序列化结果数组，总长度超过 `MAX_OUTPUT_CHARS` 时按尾部裁剪并附带截断提示。
fn serialize_with_cap<T: Serialize>(items: &[T]) -> Result<String, String> {
    let full = serde_json::to_string(items).map_err(|e| format!("序列化失败: {e}"))?;
    if full.chars().count() <= MAX_OUTPUT_CHARS {
        return Ok(full);
    }

    let mut lo = 0usize;
    let mut hi = items.len();
    let note = format!("输出超出 {MAX_OUTPUT_CHARS} 字符上限，已截断，请缩小查询范围");
    while lo < hi {
        let mid = lo.midpoint(hi + 1);
        let candidate = json!({
            "items": &items[..mid],
            "truncated": true,
            "note": &note,
        })
        .to_string();
        if candidate.chars().count() <= MAX_OUTPUT_CHARS {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }

    Ok(json!({
        "items": &items[..lo],
        "truncated": true,
        "note": note,
    })
    .to_string())
}

fn clean_opt(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn escape_fts_phrase(q: &str) -> String {
    format!("\"{}\"", q.replace('"', "\"\""))
}

fn like_pattern(q: &str) -> String {
    let escaped = q
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

pub(crate) fn now_utc_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 将 UTC 毫秒时间戳格式化为 `YYYY-MM-DDTHH:MM:SSZ`（无外部日期库依赖）。
pub(crate) fn format_utc_ms(ts_ms: i64) -> String {
    let secs = ts_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };

    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;
    use serde_json::Value;

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("内存库应能连接");
        store::migrate(&pool).await.expect("迁移应成功");
        pool
    }

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(format_utc_ms(0), "1970-01-01T00:00:00Z");
        // 2024-02-29T12:34:56Z (闰年)
        assert_eq!(format_utc_ms(1_709_210_096_000), "2024-02-29T12:34:56Z");
        assert_eq!(format_utc_ms(1_764_779_400_000), "2025-12-03T16:30:00Z");
        assert_eq!(format_utc_ms(1_796_315_400_000), "2026-12-03T16:30:00Z");
    }

    #[test]
    fn persona_tools_three_state_filtering() {
        let all = definitions_for_persona(None);
        assert_eq!(all.len(), 3);

        let disabled = definitions_for_persona(Some(&[]));
        assert!(disabled.is_empty());

        let whitelist = vec!["search_messages".to_string(), "unknown_tool".to_string()];
        let filtered = definitions_for_persona(Some(&whitelist));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].function.name, "search_messages");
    }

    #[tokio::test]
    async fn search_messages_covers_fts_special_chars_short_like_group_and_hours() {
        let pool = test_pool().await;
        let base_now = 1_765_000_000_000i64;

        let rows = [
            (
                "1001",
                Some("计科一班"),
                "u1",
                Some("班长"),
                "m1",
                "周五截止提交 \"实验报告\" AND (注意格式)*",
                base_now - 3_600_000,
            ),
            (
                "1002",
                Some("算法竞赛群"),
                "u2",
                Some("队长"),
                "m2",
                "今晚打题 AC 了两道",
                base_now - 2 * 3_600_000,
            ),
            (
                "1001",
                Some("计科一班"),
                "u3",
                None,
                "m3",
                "很久以前的实验报告通知",
                base_now - 100 * 3_600_000,
            ),
        ];
        for (gid, gname, sid, sname, mid, text, ts) in rows {
            sqlx::query(
                "INSERT INTO messages (platform, self_id, group_id, group_name, sender_id, sender_name, message_id, text, ts)
                 VALUES ('qq', '200', ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .bind(gid)
            .bind(gname)
            .bind(sid)
            .bind(sname)
            .bind(mid)
            .bind(text)
            .bind(ts)
            .execute(&pool)
            .await
            .unwrap();
        }

        // >= 3 字且含特殊字符，走 FTS5 安全转义
        let out = execute_at(
            &pool,
            "search_messages",
            r#"{"query":"\"实验报告\" AND"}"#,
            base_now,
        )
        .await;
        let arr: Vec<Value> = serde_json::from_str(&out).expect("应返回 JSON 数组");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["group_id"], "1001");
        assert_eq!(arr[0]["ts_utc"], format_utc_ms(base_now - 3_600_000));

        // 1-2 字短词降级 LIKE
        let out_short = execute_at(&pool, "search_messages", r#"{"query":"AC"}"#, base_now).await;
        let arr_short: Vec<Value> = serde_json::from_str(&out_short).expect("短词应降级 LIKE");
        assert_eq!(arr_short.len(), 1);
        assert_eq!(arr_short[0]["group_name"], "算法竞赛群");

        // group_name + hours_ago 过滤
        let out_window = execute_at(
            &pool,
            "search_messages",
            r#"{"group_name":"计科","hours_ago":24}"#,
            base_now,
        )
        .await;
        let arr_window: Vec<Value> = serde_json::from_str(&out_window).expect("窗口查询应成功");
        assert_eq!(arr_window.len(), 1);
        assert_eq!(arr_window[0]["sender_name"], "班长");
    }

    #[tokio::test]
    async fn search_messages_truncates_output_within_6000_chars() {
        let pool = test_pool().await;
        let base_now = 1_765_000_000_000i64;
        let long_text = "测".repeat(500);
        for i in 0..30i64 {
            sqlx::query(
                "INSERT INTO messages (platform, self_id, group_id, group_name, sender_id, sender_name, message_id, text, ts)
                 VALUES ('qq', '200', '9001', '大群', 'u1', '同学', ?1, ?2, ?3)",
            )
            .bind(format!("msg_{i}"))
            .bind(&long_text)
            .bind(base_now - i * 1000)
            .execute(&pool)
            .await
            .unwrap();
        }

        let out = execute_at(&pool, "search_messages", r#"{"limit":30}"#, base_now).await;
        assert!(
            out.chars().count() <= MAX_OUTPUT_CHARS,
            "输出长度不应超过 {MAX_OUTPUT_CHARS}，实际 {}",
            out.chars().count()
        );
        let v: Value = serde_json::from_str(&out).expect("截断输出仍应为合法 JSON");
        assert_eq!(v["truncated"], true);
        assert!(!v["items"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn list_sources_and_list_important_and_error_handling() {
        let pool = test_pool().await;
        let base_now = 1_765_000_000_000i64;

        sqlx::query(
            "INSERT INTO sources (platform, scope, external_id, name, status, last_seen_at, message_count)
             VALUES ('qq', 'group', '1001', '教务通知群', 'enabled', ?1, 42),
                    ('qq', 'group', '1002', '闲聊群', 'pending', ?2, 3)",
        )
        .bind(base_now - 1000)
        .bind(base_now - 2000)
        .execute(&pool)
        .await
        .unwrap();

        let src_out = execute_at(&pool, "list_sources", "{}", base_now).await;
        let src_arr: Vec<Value> = serde_json::from_str(&src_out).unwrap();
        assert_eq!(src_arr.len(), 1);
        assert_eq!(src_arr[0]["external_id"], "1001");

        let src_all = execute_at(&pool, "list_sources", r#"{"status":"all"}"#, base_now).await;
        let src_all_arr: Vec<Value> = serde_json::from_str(&src_all).unwrap();
        assert_eq!(src_all_arr.len(), 2);

        // 重要消息
        sqlx::query(
            "INSERT INTO messages (platform, self_id, group_id, group_name, sender_id, sender_name, message_id, text, ts)
             VALUES ('qq', '200', '1001', '教务通知群', 'u9', '辅导员', 'imp1', '明天提交登记表', ?1)",
        )
        .bind(base_now - 1_800_000)
        .execute(&pool)
        .await
        .unwrap();
        let mid: (i64,) = sqlx::query_as("SELECT id FROM messages WHERE message_id = 'imp1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO important (message_id, score, category, summary, action, deadline, notified, created_at)
             VALUES (?1, 0.92, '通知', '明天提交登记表', '填写并提交', '2026-12-08', 1, ?2)",
        )
        .bind(mid.0)
        .bind(base_now - 1_700_000)
        .execute(&pool)
        .await
        .unwrap();

        let imp_out = execute_at(&pool, "list_important", r#"{"hours_ago":24}"#, base_now).await;
        let imp_arr: Vec<Value> = serde_json::from_str(&imp_out).unwrap();
        assert_eq!(imp_arr.len(), 1);
        assert_eq!(imp_arr[0]["summary"], "明天提交登记表");
        assert_eq!(imp_arr[0]["group_name"], "教务通知群");

        // 未知工具与非法 JSON 优雅降级
        let unknown = execute_at(&pool, "drop_db", "{}", base_now).await;
        let unknown_v: Value = serde_json::from_str(&unknown).unwrap();
        assert!(unknown_v["error"].as_str().unwrap().contains("未知工具"));

        let bad_json = execute_at(&pool, "search_messages", "{not-json", base_now).await;
        let bad_v: Value = serde_json::from_str(&bad_json).unwrap();
        assert!(bad_v["error"].as_str().unwrap().contains("JSON"));
    }
}
