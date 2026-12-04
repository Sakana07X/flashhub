//! 可热更新的运行时配置：文件配置打底，面板覆盖优先。

use im_hub_core::config::{Config, FilterConfig, PushConfig, QaConfig};
use im_hub_core::llm::client::LlmClient;
use im_hub_core::runtime as rt;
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
    /// 面板覆盖项，api_key 已脱敏，可直接回给前端。
    pub overrides: BTreeMap<String, String>,
}

pub struct BuildReport {
    pub cfg: HotCfg,
    pub error: Option<String>,
}

pub fn build(cfg: &Config, ov: &BTreeMap<String, String>) -> BuildReport {
    let mut filter = cfg.filter.clone();
    if let Some(v) = ov.get(rt::FILTER_MIN_LENGTH).and_then(|v| v.parse::<usize>().ok()) {
        filter.min_length = v;
    }
    if let Some(v) = ov.get(rt::FILTER_KEYWORDS) {
        filter.keywords = rt::split_list(v);
    }

    let mut push = cfg.push.clone();
    if let Some(v) = ov.get(rt::PUSH_MAX_PER_MINUTE).and_then(|v| v.parse::<u32>().ok()) {
        push.max_per_minute = v;
    }
    if let Some(v) = ov.get(rt::PUSH_QUIET_HOURS) {
        push.quiet_hours = rt::split_list(v);
    }
    if let Some(v) = ov.get(rt::PUSH_THRESHOLD).and_then(|v| v.parse::<f32>().ok()) {
        push.important_threshold = v;
    }

    let owner_qq = ov
        .get(rt::OWNER_QQ)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| cfg.owner.qq.clone());

    let llm_base_url = ov
        .get(rt::LLM_BASE_URL)
        .cloned()
        .unwrap_or_else(|| cfg.llm.base_url.clone());
    let llm_text_model = ov
        .get(rt::LLM_TEXT_MODEL)
        .cloned()
        .unwrap_or_else(|| cfg.llm.text_model.clone());
    let llm_vision_model = match ov.get(rt::LLM_VISION_MODEL) {
        Some(v) if v.trim().is_empty() => None,
        Some(v) => Some(v.clone()),
        None => cfg.llm.vision_model.clone(),
    };
    let api_key = match ov.get(rt::LLM_API_KEY) {
        Some(v) if !v.trim().is_empty() => Some(v.trim().to_string()),
        _ => cfg.read_api_key().ok().filter(|s| !s.trim().is_empty()),
    };
    let api_key_set = api_key.is_some();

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
            overrides: masked,
        },
        error,
    }
}
