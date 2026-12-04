//! 运行时设置覆盖：面板写入的项落在 settings 表，启动后叠加到 Config 上。

use sqlx::SqlitePool;
use std::collections::BTreeMap;

pub const OWNER_QQ: &str = "owner.qq";
pub const LLM_BASE_URL: &str = "llm.base_url";
pub const LLM_TEXT_MODEL: &str = "llm.text_model";
pub const LLM_VISION_MODEL: &str = "llm.vision_model";
pub const LLM_API_KEY: &str = "llm.api_key";
pub const PUSH_MAX_PER_MINUTE: &str = "push.max_per_minute";
pub const PUSH_QUIET_HOURS: &str = "push.quiet_hours";
pub const PUSH_THRESHOLD: &str = "push.important_threshold";
pub const FILTER_MIN_LENGTH: &str = "filter.min_length";
pub const FILTER_KEYWORDS: &str = "filter.keywords";

/// 允许面板写入的键。其余键即使存在于表中也不参与叠加。
pub const WRITABLE: &[&str] = &[
    OWNER_QQ,
    LLM_BASE_URL,
    LLM_TEXT_MODEL,
    LLM_VISION_MODEL,
    LLM_API_KEY,
    PUSH_MAX_PER_MINUTE,
    PUSH_QUIET_HOURS,
    PUSH_THRESHOLD,
    FILTER_MIN_LENGTH,
    FILTER_KEYWORDS,
];

pub async fn load(pool: &SqlitePool) -> anyhow::Result<BTreeMap<String, String>> {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM settings")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .filter(|(k, _)| WRITABLE.contains(&k.as_str()))
        .filter(|(_, v)| !v.is_empty())
        .collect())
}

/// 空字符串表示清除该覆盖项。
pub async fn put(pool: &SqlitePool, kv: &BTreeMap<String, String>) -> anyhow::Result<()> {
    for k in kv.keys() {
        if !WRITABLE.contains(&k.as_str()) {
            anyhow::bail!("不允许写入的设置项: {k}");
        }
    }
    let mut tx = pool.begin().await?;
    for (k, v) in kv {
        if v.is_empty() {
            sqlx::query("DELETE FROM settings WHERE key = ?1")
                .bind(k)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query(
                "INSERT INTO settings(key, value) VALUES(?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )
            .bind(k)
            .bind(v)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// 把逗号/换行分隔的字符串拆成列表（兼容中文逗号）。
pub fn split_list(s: &str) -> Vec<String> {
    s.split([',', '\n', '，'])
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_list_handles_mixed_separators() {
        assert_eq!(
            split_list("实验室, 作业 ，报名\n 通知"),
            vec!["实验室", "作业", "报名", "通知"]
        );
    }

    #[test]
    fn writable_rejects_unknown_key() {
        assert!(!WRITABLE.contains(&"server.token"));
        assert!(WRITABLE.contains(&OWNER_QQ));
    }
}
