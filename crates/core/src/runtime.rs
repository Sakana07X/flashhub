//! 运行时设置覆盖：面板写入的项落在 settings 表，启动后叠加到 Config 上。

use sqlx::SqlitePool;
use std::collections::BTreeMap;

pub const OWNER_QQ: &str = "owner.qq";
pub const LLM_BASE_URL: &str = "llm.base_url";
pub const LLM_TEXT_MODEL: &str = "llm.text_model";
pub const LLM_VISION_MODEL: &str = "llm.vision_model";
pub const LLM_API_KEY: &str = "llm.api_key";
pub const LLM_CATEGORIES: &str = "llm.categories";
pub const PUSH_MAX_PER_MINUTE: &str = "push.max_per_minute";
pub const PUSH_QUIET_HOURS: &str = "push.quiet_hours";
pub const PUSH_THRESHOLD: &str = "push.important_threshold";
pub const FILTER_MIN_LENGTH: &str = "filter.min_length";
pub const FILTER_KEYWORDS: &str = "filter.keywords";
pub const UPDATE_MODE: &str = "update.mode";
pub const UPDATE_INTERVAL_HOURS: &str = "update.interval_hours";

pub const DEFAULT_UPDATE_MODE: &str = "manual";
pub const DEFAULT_UPDATE_INTERVAL_HOURS: u32 = 24;
pub const MIN_UPDATE_INTERVAL_HOURS: u32 = 1;
pub const MAX_UPDATE_INTERVAL_HOURS: u32 = 720;

/// 归一化服务端更新模式：仅接受 `"manual"` 或 `"auto"`（忽略首尾空白与大小写）。
pub fn normalize_update_mode(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "manual" => Some("manual"),
        "auto" => Some("auto"),
        _ => None,
    }
}

/// 允许面板写入的键。其余键即使存在于表中也不参与叠加。
pub const WRITABLE: &[&str] = &[
    OWNER_QQ,
    LLM_BASE_URL,
    LLM_TEXT_MODEL,
    LLM_VISION_MODEL,
    LLM_API_KEY,
    LLM_CATEGORIES,
    PUSH_MAX_PER_MINUTE,
    PUSH_QUIET_HOURS,
    PUSH_THRESHOLD,
    FILTER_MIN_LENGTH,
    FILTER_KEYWORDS,
    UPDATE_MODE,
    UPDATE_INTERVAL_HOURS,
];

/// 默认重要消息分类维度。
pub const DEFAULT_CATEGORIES: &[&str] = &["通知", "作业", "考试", "活动", "其他"];

/// 返回默认分类列表。
pub fn default_categories() -> Vec<String> {
    DEFAULT_CATEGORIES
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// 清洗分类列表：去首尾空白、过滤空项与含控制字符项、截断单项至 16 字符、去重保序、最多保留 20 项；
/// 清洗后为空则回退为 `DEFAULT_CATEGORIES`。
pub fn normalize_categories(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            continue;
        }
        let clipped: String = trimmed.chars().take(16).collect();
        if clipped.is_empty() || out.iter().any(|existing| existing == &clipped) {
            continue;
        }
        out.push(clipped);
        if out.len() >= 20 {
            break;
        }
    }
    if out.is_empty() {
        default_categories()
    } else {
        out
    }
}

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
        assert!(WRITABLE.contains(&LLM_CATEGORIES));
    }

    #[test]
    fn normalize_categories_dedups_clips_filters_and_falls_back() {
        assert_eq!(normalize_categories(&[]), default_categories());
        assert_eq!(
            normalize_categories(&["".into(), "   ".into(), "bad\nline".into(), "x\x07y".into()]),
            default_categories()
        );

        let long_item = "一二三四五六七八九十一二三四五六七八";
        let got = normalize_categories(&[
            "  科研  ".into(),
            "竞赛".into(),
            "科研".into(),
            "含\t控制符".into(),
            long_item.into(),
        ]);
        assert_eq!(
            got,
            vec!["科研", "竞赛", "一二三四五六七八九十一二三四五六"]
        );

        let many: Vec<String> = (1..=25).map(|i| format!("分类{i}")).collect();
        let capped = normalize_categories(&many);
        assert_eq!(capped.len(), 20);
        assert_eq!(capped.first().map(String::as_str), Some("分类1"));
        assert_eq!(capped.last().map(String::as_str), Some("分类20"));
    }
}
