//! 运行时设置覆盖：面板写入的项落在 settings 表，启动后叠加到 Config 上。

use serde::{Deserialize, Serialize};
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
pub const FILTER_MODE: &str = "filter.mode";
pub const FILTER_MIN_LENGTH: &str = "filter.min_length";
pub const FILTER_KEYWORDS: &str = "filter.keywords";
pub const UPDATE_MODE: &str = "update.mode";
pub const UPDATE_INTERVAL_HOURS: &str = "update.interval_hours";

pub const BOT_ENABLED: &str = "bot.enabled";
pub const BOT_BUILTIN_COMMANDS: &str = "bot.builtin_commands";
pub const BOT_LLM_QA: &str = "bot.llm_qa";
pub const BOT_ALLOW_PRIVATE: &str = "bot.allow_private";
pub const BOT_ALLOW_GROUP: &str = "bot.allow_group";
pub const BOT_SEND_ONLY_ALLOW_GROUP: &str = "bot.send_only_allow_group";
pub const BOT_GROUP_REQUIRE_AT_OR_PREFIX: &str = "bot.group_require_at_or_prefix";
pub const BOT_OWNER_ONLY: &str = "bot.owner_only";
pub const BOT_COMMAND_PREFIX: &str = "bot.command_prefix";

/// 服务端机器人热策略开关。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPolicy {
    pub enabled: bool,
    pub builtin_commands: bool,
    pub llm_qa: bool,
    pub allow_private: bool,
    pub allow_group: bool,
    pub send_only_allow_group: bool,
    pub group_require_at_or_prefix: bool,
    pub owner_only: bool,
    pub command_prefix: String,
}

impl Default for BotPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            builtin_commands: true,
            llm_qa: true,
            allow_private: true,
            allow_group: true,
            send_only_allow_group: false,
            group_require_at_or_prefix: true,
            owner_only: true,
            command_prefix: "/".to_string(),
        }
    }
}

/// 解析布尔配置开关（忽略大小写与首尾空白）。
pub fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// 校验并归一化机器人指令前缀：长度 1-4，且不含任何空白或控制字符。
pub fn normalize_command_prefix(raw: &str) -> Option<String> {
    let len = raw.chars().count();
    if !(1..=4).contains(&len) || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(raw.to_string())
}

impl BotPolicy {
    /// 从数据库 settings 覆盖表构造 `BotPolicy`（缺省或非法项回退默认值）。
    pub fn from_overrides(ov: &BTreeMap<String, String>) -> Self {
        let mut policy = Self::default();
        if let Some(v) = ov.get(BOT_ENABLED).and_then(|s| parse_bool_flag(s)) {
            policy.enabled = v;
        }
        if let Some(v) = ov
            .get(BOT_BUILTIN_COMMANDS)
            .and_then(|s| parse_bool_flag(s))
        {
            policy.builtin_commands = v;
        }
        if let Some(v) = ov.get(BOT_LLM_QA).and_then(|s| parse_bool_flag(s)) {
            policy.llm_qa = v;
        }
        if let Some(v) = ov.get(BOT_ALLOW_PRIVATE).and_then(|s| parse_bool_flag(s)) {
            policy.allow_private = v;
        }
        if let Some(v) = ov.get(BOT_ALLOW_GROUP).and_then(|s| parse_bool_flag(s)) {
            policy.allow_group = v;
        }
        if let Some(v) = ov
            .get(BOT_SEND_ONLY_ALLOW_GROUP)
            .and_then(|s| parse_bool_flag(s))
        {
            policy.send_only_allow_group = v;
        }
        if let Some(v) = ov
            .get(BOT_GROUP_REQUIRE_AT_OR_PREFIX)
            .and_then(|s| parse_bool_flag(s))
        {
            policy.group_require_at_or_prefix = v;
        }
        if let Some(v) = ov.get(BOT_OWNER_ONLY).and_then(|s| parse_bool_flag(s)) {
            policy.owner_only = v;
        }
        if let Some(v) = ov
            .get(BOT_COMMAND_PREFIX)
            .and_then(|s| normalize_command_prefix(s))
        {
            policy.command_prefix = v;
        }
        policy
    }
}

pub const DEFAULT_UPDATE_MODE: &str = "manual";
pub const DEFAULT_UPDATE_INTERVAL_HOURS: u32 = 24;
pub const MIN_UPDATE_INTERVAL_HOURS: u32 = 1;
pub const MAX_UPDATE_INTERVAL_HOURS: u32 = 720;

/// 归一化初筛过滤模式：仅接受 `"smart"` 或 `"strict"`（忽略首尾空白与大小写）。
pub fn normalize_filter_mode(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "smart" => Some("smart"),
        "strict" => Some("strict"),
        _ => None,
    }
}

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
    FILTER_MODE,
    FILTER_MIN_LENGTH,
    FILTER_KEYWORDS,
    UPDATE_MODE,
    UPDATE_INTERVAL_HOURS,
    BOT_ENABLED,
    BOT_BUILTIN_COMMANDS,
    BOT_LLM_QA,
    BOT_ALLOW_PRIVATE,
    BOT_ALLOW_GROUP,
    BOT_SEND_ONLY_ALLOW_GROUP,
    BOT_GROUP_REQUIRE_AT_OR_PREFIX,
    BOT_OWNER_ONLY,
    BOT_COMMAND_PREFIX,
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

    #[test]
    fn bot_policy_helpers_and_overrides() {
        assert_eq!(parse_bool_flag("TRUE"), Some(true));
        assert_eq!(parse_bool_flag(" 1 "), Some(true));
        assert_eq!(parse_bool_flag("false"), Some(false));
        assert_eq!(parse_bool_flag("0"), Some(false));
        assert_eq!(parse_bool_flag("maybe"), None);

        assert_eq!(normalize_command_prefix("/"), Some("/".into()));
        assert_eq!(normalize_command_prefix("!bot"), Some("!bot".into()));
        assert_eq!(normalize_command_prefix(""), None);
        assert_eq!(normalize_command_prefix(" "), None);
        assert_eq!(normalize_command_prefix("/ "), None);
        assert_eq!(normalize_command_prefix("a\nb"), None);
        assert_eq!(normalize_command_prefix("12345"), None);

        let mut ov = BTreeMap::new();
        ov.insert(BOT_ENABLED.into(), "false".into());
        ov.insert(BOT_SEND_ONLY_ALLOW_GROUP.into(), "true".into());
        ov.insert(BOT_COMMAND_PREFIX.into(), "!".into());
        let p = BotPolicy::from_overrides(&ov);
        assert!(!p.enabled);
        assert!(p.send_only_allow_group);
        assert_eq!(p.command_prefix, "!");
        assert!(p.owner_only);
    }
}
