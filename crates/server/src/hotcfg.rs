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
    pub filter: FilterConfig,
    pub push: PushConfig,
    pub qa: QaConfig,
    pub llm: Option<Arc<LlmClient>>,
    pub llm_base_url: String,
    pub llm_text_model: String,
    pub llm_vision_model: Option<String>,
    pub api_key_set: bool,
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

/// 空值与部署脚本残留的占位符（__XXX__）都视为未配置，避免把假地址当成可用配置。
fn clean(v: &str) -> Option<String> {
    let t = v.trim();
    if t.is_empty() || t.starts_with("__") {
        None
    } else {
        Some(t.to_string())
    }
}

pub fn build(cfg: &Config, ov: &BTreeMap<String, String>) -> BuildReport {
    let mut filter = cfg.filter.clone();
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

    let owner_qq = ov
        .get(rt::OWNER_QQ)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| cfg.owner.qq.clone());

    let llm_base_url = ov
        .get(rt::LLM_BASE_URL)
        .and_then(|v| clean(v))
        .or_else(|| clean(&cfg.llm.base_url))
        .unwrap_or_default();
    let llm_text_model = ov
        .get(rt::LLM_TEXT_MODEL)
        .and_then(|v| clean(v))
        .or_else(|| clean(&cfg.llm.text_model))
        .unwrap_or_default();
    let llm_vision_model = match ov.get(rt::LLM_VISION_MODEL) {
        Some(v) => clean(v),
        None => cfg.llm.vision_model.as_deref().and_then(clean),
    };
    let api_key = ov
        .get(rt::LLM_API_KEY)
        .and_then(|v| clean(v))
        .or_else(|| cfg.read_api_key().ok().and_then(|s| clean(&s)));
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
            filter,
            push,
            qa: cfg.qa.clone(),
            llm,
            llm_base_url,
            llm_text_model,
            llm_vision_model,
            api_key_set,
            categories,
            update_mode,
            update_interval_hours,
            bot,
            overrides: masked,
        },
        error,
    }
}
