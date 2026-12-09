//! 可热更新的运行时配置：文件配置打底，面板覆盖优先。

use flash_hub_core::config::{Config, FilterConfig, PushConfig, QaConfig};
use flash_hub_core::llm::client::LlmClient;
use flash_hub_core::runtime as rt;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct HotCfg {
    pub owner_qq: String,
    /// 管理员 QQ 来源：`"panel"`（面板覆盖）/ `"file"`（配置文件）/ `"none"`（均未配置）。
    pub owner_qq_source: &'static str,
    pub filter: FilterConfig,
    pub push: PushConfig,
    pub qa: QaConfig,
    pub llm: Option<Arc<LlmClient>>,
    pub llm_base_url: String,
    pub llm_text_model: String,
    pub llm_vision_model: Option<String>,
    /// 清洗后的有效 LLM 密钥，**仅服务端内存使用**（连通性测试回退用）。
    ///
    /// 绝不序列化、写日志或出现在任何 GET 响应里；对外只暴露 `api_key_set` / `api_key_source`。
    pub(crate) llm_api_key: Option<String>,
    pub api_key_set: bool,
    /// 密钥来源：`"panel"`（面板覆盖）/ `"file"`（服务端密钥文件）/ `"none"`（均未配置）。
    pub api_key_source: &'static str,
    /// 服务端密钥文件是否提供了有效的非占位密钥，供面板精确提示清除后的回退行为。
    pub api_key_file_set: bool,
    pub categories: Vec<String>,
    pub update_mode: String,
    pub update_interval_hours: u32,
    pub bot: rt::BotPolicy,
    /// 面板覆盖项，api_key 已脱敏，可直接回给前端。
    pub overrides: BTreeMap<String, String>,
}

pub struct BuildReport {
    pub cfg: HotCfg,
    pub error: Option<String>,
}

/// 部署脚本残留的常见占位词，忽略大小写按整值比较。
const PLACEHOLDERS: [&str; 18] = [
    "placeholder",
    "replace_me",
    "replace-me",
    "changeme",
    "change_me",
    "change-me",
    "your_api_key",
    "your-api-key",
    "your_key",
    "your-key",
    "todo",
    "none",
    "null",
    "dummy",
    "example",
    "sk-xxx",
    "sk-xxxx",
    "sk-placeholder",
];

/// 忽略大小写判断整值是否命中常见占位词。
fn is_placeholder(t: &str) -> bool {
    PLACEHOLDERS.iter().any(|p| t.eq_ignore_ascii_case(p))
}

/// 空值、部署脚本残留的占位符（`__XXX__`、`<api-key>`、`placeholder` 等）都视为未配置，
/// 避免把假密钥或假地址当成可用配置回给面板。
///
/// 同时供 `api::llm_test` 复用于入参密钥清洗，保证「面板保存」与「连通性测试」判定一致。
pub(crate) fn clean_value(v: &str) -> Option<String> {
    let t = v.trim();
    if t.is_empty() || t.starts_with("__") {
        return None;
    }
    if t.starts_with('<') && t.ends_with('>') {
        return None;
    }
    if is_placeholder(t) {
        return None;
    }
    Some(t.to_string())
}

pub fn build(cfg: &Config, ov: &BTreeMap<String, String>) -> BuildReport {
    let mut filter = cfg.filter.clone();
    if let Some(v) = ov
        .get(rt::FILTER_MODE)
        .and_then(|v| rt::normalize_filter_mode(v))
    {
        filter.mode = v.to_string();
    }
    if let Some(v) = ov
        .get(rt::FILTER_MIN_LENGTH)
        .and_then(|v| v.parse::<usize>().ok())
    {
        filter.min_length = v;
    }
    if let Some(v) = ov.get(rt::FILTER_KEYWORDS) {
        filter.keywords = rt::split_list(v);
    }

    let mut push = cfg.push.clone();
    if let Some(v) = ov
        .get(rt::PUSH_MAX_PER_MINUTE)
        .and_then(|v| v.parse::<u32>().ok())
    {
        push.max_per_minute = v;
    }
    if let Some(v) = ov.get(rt::PUSH_QUIET_HOURS) {
        // 面板按「HH:MM-HH:MM」每行一个区间提交，配置里是成对数组，这里统一展开成对。
        let mut pairs: Vec<String> = Vec::new();
        for item in rt::split_list(v) {
            match item.split_once('-') {
                Some((a, b)) => {
                    pairs.push(a.trim().to_string());
                    pairs.push(b.trim().to_string());
                }
                None => pairs.push(item.trim().to_string()),
            }
        }
        push.quiet_hours = pairs;
    }
    if let Some(v) = ov
        .get(rt::PUSH_THRESHOLD)
        .and_then(|v| v.parse::<f32>().ok())
    {
        push.important_threshold = v;
    }

    // 管理员 QQ 同样过滤占位符：配置里写 __OWNER_QQ__ / placeholder 一律视为未配置。
    let panel_owner_qq = ov.get(rt::OWNER_QQ).and_then(|v| clean_value(v));
    let file_owner_qq = clean_value(&cfg.owner.qq);
    let owner_qq_source = if panel_owner_qq.is_some() {
        "panel"
    } else if file_owner_qq.is_some() {
        "file"
    } else {
        "none"
    };
    let owner_qq = panel_owner_qq.or(file_owner_qq).unwrap_or_default();

    let llm_base_url = ov
        .get(rt::LLM_BASE_URL)
        .and_then(|v| clean_value(v))
        .or_else(|| clean_value(&cfg.llm.base_url))
        .unwrap_or_default();
    let llm_text_model = ov
        .get(rt::LLM_TEXT_MODEL)
        .and_then(|v| clean_value(v))
        .or_else(|| clean_value(&cfg.llm.text_model))
        .unwrap_or_default();
    let llm_vision_model = match ov.get(rt::LLM_VISION_MODEL) {
        Some(v) => clean_value(v),
        None => cfg.llm.vision_model.as_deref().and_then(clean_value),
    };
    let panel_api_key = ov.get(rt::LLM_API_KEY).and_then(|v| clean_value(v));
    let file_api_key = cfg.read_api_key().ok().and_then(|s| clean_value(&s));
    // 只有服务端密钥文件里是有效非占位密钥时才算「有文件回退」，供面板决定清除提示。
    let api_key_file_set = file_api_key.is_some();
    let api_key_source = if panel_api_key.is_some() {
        "panel"
    } else if api_key_file_set {
        "file"
    } else {
        "none"
    };
    let api_key = panel_api_key.or(file_api_key);
    let api_key_set = api_key.is_some();
    let categories = ov
        .get(rt::LLM_CATEGORIES)
        .map(|v| rt::normalize_categories(&rt::split_list(v)))
        .unwrap_or_else(rt::default_categories);
    let update_mode = ov
        .get(rt::UPDATE_MODE)
        .and_then(|v| rt::normalize_update_mode(v))
        .unwrap_or(rt::DEFAULT_UPDATE_MODE)
        .to_string();
    let update_interval_hours = ov
        .get(rt::UPDATE_INTERVAL_HOURS)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|h| (rt::MIN_UPDATE_INTERVAL_HOURS..=rt::MAX_UPDATE_INTERVAL_HOURS).contains(h))
        .unwrap_or(rt::DEFAULT_UPDATE_INTERVAL_HOURS);
    let bot = rt::BotPolicy::from_overrides(ov);

    let mut error = None;
    let mut llm = None;
    if !llm_base_url.trim().is_empty() && api_key_set {
        match LlmClient::new(
            &llm_base_url,
            api_key.as_deref().unwrap_or(""),
            &llm_text_model,
            Duration::from_millis(cfg.llm.timeout_ms),
        ) {
            Ok(c) => llm = Some(Arc::new(c)),
            Err(e) => error = Some(format!("模型客户端初始化失败：{e}")),
        }
    }

    let mut masked = ov.clone();
    if let Some(v) = masked.get_mut(rt::LLM_API_KEY) {
        *v = "***".to_string();
    }

    BuildReport {
        cfg: HotCfg {
            owner_qq,
            owner_qq_source,
            filter,
            push,
            qa: cfg.qa.clone(),
            llm,
            llm_base_url,
            llm_text_model,
            llm_vision_model,
            llm_api_key: api_key,
            api_key_set,
            api_key_source,
            api_key_file_set,
            categories,
            update_mode,
            update_interval_hours,
            bot,
            overrides: masked,
        },
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flash_hub_core::config::{
        IngestConfig, LlmConfig, OneBotAccount, OneBotConfig, OwnerConfig, ServerConfig,
        VisionConfig,
    };
    use std::path::PathBuf;

    /// 构造最小可用配置，密钥文件指向调用方给定的路径。
    fn test_config(api_key_file: PathBuf) -> Config {
        Config {
            server: ServerConfig {
                bind: "127.0.0.1:0".into(),
                token: "hotcfg-test-token".into(),
                data_dir: PathBuf::from("data"),
                media_dir: PathBuf::from("media"),
            },
            onebot: OneBotConfig {
                ws_bind: "127.0.0.1:0".into(),
                small: OneBotAccount {
                    ws_path: "/onebot/small".into(),
                    http: "http://127.0.0.1:1".into(),
                    access_token: None,
                    send: None,
                    role: "interactive".into(),
                },
                big: OneBotAccount {
                    ws_path: "/onebot/big".into(),
                    http: "http://127.0.0.1:1".into(),
                    access_token: None,
                    send: None,
                    role: "readonly".into(),
                },
            },
            owner: OwnerConfig { qq: "10001".into() },
            ingest: IngestConfig::default(),
            filter: FilterConfig::default(),
            llm: LlmConfig {
                base_url: "http://127.0.0.1:1/v1".into(),
                api_key_file,
                text_model: "demo-model".into(),
                vision_model: None,
                timeout_ms: 1000,
            },
            vision: VisionConfig::default(),
            push: PushConfig::default(),
            qa: QaConfig::default(),
        }
    }

    /// 在独立临时目录写入密钥文件（`None` 表示不创建），返回配置与目录。
    fn config_with_key(content: Option<&str>) -> (Config, PathBuf) {
        let id = flash_hub_core::devices::generate_device_id();
        let dir = std::env::temp_dir().join(format!("flashhub-hotcfg-{id}"));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("llm.key");
        if let Some(c) = content {
            std::fs::write(&path, c).expect("write key");
        }
        (test_config(path), dir)
    }

    #[test]
    fn clean_rejects_placeholders_and_trims_real_values() {
        for raw in [
            "",
            "   ",
            "__LLM_API_KEY__",
            "__LLM_BASE_URL__",
            "<api-key>",
            "<your-key>",
            "placeholder",
            "PLACEHOLDER",
            "Replace_Me",
            "replace-me",
            "changeme",
            "change_me",
            "change-me",
            "your_api_key",
            "your-api-key",
            "your_key",
            "your-key",
            "TODO",
            "None",
            "null",
            "dummy",
            "example",
            "sk-xxx",
            "sk-xxxx",
            "sk-placeholder",
        ] {
            assert!(clean_value(raw).is_none(), "{raw:?} 应视为未配置");
        }
        assert_eq!(
            clean_value("  sk-live-key-123  "),
            Some("sk-live-key-123".into())
        );
        // 占位词只按整值匹配：含占位词的合法密钥不能被误杀
        assert_eq!(
            clean_value("sk-example-live"),
            Some("sk-example-live".into())
        );
        assert_eq!(clean_value("sk-none-123"), Some("sk-none-123".into()));
        assert_eq!(
            clean_value("sk-placeholder-real"),
            Some("sk-placeholder-real".into())
        );
        // 典型管理员 QQ 也不能被占位词表误伤
        assert_eq!(clean_value("10001"), Some("10001".into()));
        // 尖括号只在首尾成对时才视为模板值
        assert_eq!(clean_value("<api-key>tail"), Some("<api-key>tail".into()));
    }

    /// 服务端文件写的是占位符时，绝不能报「已配置」。
    #[test]
    fn placeholder_api_key_file_is_reported_as_unset() {
        for raw in ["placeholder", "REPLACE_ME", "__LLM_API_KEY__", "<your-key>"] {
            let (cfg, dir) = config_with_key(Some(raw));
            let report = build(&cfg, &BTreeMap::new());
            assert!(report.error.is_none(), "{raw:?} 不应产生初始化报错");
            assert!(!report.cfg.api_key_set, "{raw:?} 不应计为已配置");
            assert_eq!(report.cfg.api_key_source, "none", "{raw:?}");
            assert!(!report.cfg.api_key_file_set, "{raw:?}");
            assert!(report.cfg.llm.is_none(), "{raw:?} 不应构建模型客户端");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn real_api_key_file_is_reported_as_file_source() {
        let (cfg, dir) = config_with_key(Some("sk-live-key-abc123\n"));
        let hot = build(&cfg, &BTreeMap::new()).cfg;
        assert!(hot.api_key_set);
        assert_eq!(hot.api_key_source, "file");
        assert!(hot.api_key_file_set);
        assert!(hot.llm.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_api_key_file_is_reported_as_unset() {
        let (cfg, dir) = config_with_key(None);
        let hot = build(&cfg, &BTreeMap::new()).cfg;
        assert!(!hot.api_key_set);
        assert_eq!(hot.api_key_source, "none");
        assert!(!hot.api_key_file_set);
        assert!(hot.llm.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 面板覆盖优先；清除覆盖后按服务端文件是否有效分别回退到 file / none。
    #[test]
    fn panel_override_reports_panel_and_falls_back_after_clear() {
        let (cfg, dir) = config_with_key(Some("sk-file-key-777"));
        let panel = BTreeMap::from([(rt::LLM_API_KEY.to_string(), "sk-panel-key-888".to_string())]);

        let hot = build(&cfg, &panel).cfg;
        assert_eq!(hot.api_key_source, "panel");
        assert!(hot.api_key_set);
        assert!(hot.api_key_file_set);
        assert!(hot.llm.is_some());

        // 面板写入占位符等同于未配置，仍回退到服务端文件
        let placeholder_panel =
            BTreeMap::from([(rt::LLM_API_KEY.to_string(), "<api-key>".to_string())]);
        let hot = build(&cfg, &placeholder_panel).cfg;
        assert_eq!(hot.api_key_source, "file");
        assert!(hot.api_key_set);

        // 清除面板覆盖：有文件兜底则回退到 file
        let hot = build(&cfg, &BTreeMap::new()).cfg;
        assert_eq!(hot.api_key_source, "file");
        assert!(hot.api_key_file_set);
        let _ = std::fs::remove_dir_all(&dir);

        // 服务端文件是占位符时，清除面板覆盖后彻底停用
        let (cfg, dir) = config_with_key(Some("placeholder"));
        let hot = build(&cfg, &panel).cfg;
        assert_eq!(hot.api_key_source, "panel");
        assert!(!hot.api_key_file_set);
        let hot = build(&cfg, &BTreeMap::new()).cfg;
        assert_eq!(hot.api_key_source, "none");
        assert!(!hot.api_key_set);
        assert!(hot.llm.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 管理员 QQ 来源：panel / file / none，占位符与空串一律按未配置处理。
    #[test]
    fn owner_qq_source_reports_panel_file_and_none() {
        let (cfg, dir) = config_with_key(None);

        // 配置文件里是有效 QQ：来源 file
        let hot = build(&cfg, &BTreeMap::new()).cfg;
        assert_eq!(hot.owner_qq_source, "file");
        assert_eq!(hot.owner_qq, "10001");

        // 面板覆盖优先：来源 panel
        let panel = BTreeMap::from([(rt::OWNER_QQ.to_string(), "20002".to_string())]);
        let hot = build(&cfg, &panel).cfg;
        assert_eq!(hot.owner_qq_source, "panel");
        assert_eq!(hot.owner_qq, "20002");

        // 面板写占位符等同于未配置，回退到配置文件的 10001
        let placeholder_panel =
            BTreeMap::from([(rt::OWNER_QQ.to_string(), "__OWNER_QQ__".to_string())]);
        let hot = build(&cfg, &placeholder_panel).cfg;
        assert_eq!(hot.owner_qq_source, "file");
        assert_eq!(hot.owner_qq, "10001");

        // 配置文件是空串 / 占位符：来源 none，且 owner_qq 归零为空串
        for raw in ["", "   ", "__OWNER_QQ__", "placeholder"] {
            let mut blank = test_config(PathBuf::from("nonexistent"));
            blank.owner.qq = raw.to_string();
            let hot = build(&blank, &BTreeMap::new()).cfg;
            assert_eq!(hot.owner_qq_source, "none", "{raw:?}");
            assert!(hot.owner_qq.is_empty(), "{raw:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
