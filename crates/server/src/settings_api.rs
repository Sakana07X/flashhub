//! 设置写接口：PUT /api/settings。

use crate::hotcfg;
use crate::state::AppState;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use flash_hub_core::runtime as rt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

type Fail = (StatusCode, Json<Value>);
type Res = Result<Json<Value>, Fail>;

fn bad(msg: impl Into<String>) -> Fail {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "ok": false, "error": { "code": "VALIDATION", "message": msg.into() } })),
    )
}

fn internal(msg: impl Into<String>) -> Fail {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "ok": false, "error": { "code": "INTERNAL", "message": msg.into() } })),
    )
}

#[derive(Debug, Default, Deserialize)]
pub struct SettingsPatch {
    pub owner_qq: Option<String>,
    pub llm_base_url: Option<String>,
    pub llm_text_model: Option<String>,
    pub llm_vision_model: Option<String>,
    pub llm_api_key: Option<String>,
    pub llm_categories: Option<Vec<String>>,
    pub push_max_per_minute: Option<u32>,
    pub push_quiet_hours: Option<Vec<String>>,
    pub push_important_threshold: Option<f32>,
    pub filter_mode: Option<String>,
    pub filter_min_length: Option<usize>,
    pub filter_keywords: Option<Vec<String>>,
    pub bot_enabled: Option<bool>,
    pub bot_builtin_commands: Option<bool>,
    pub bot_llm_qa: Option<bool>,
    pub bot_allow_private: Option<bool>,
    pub bot_allow_group: Option<bool>,
    pub bot_send_only_allow_group: Option<bool>,
    pub bot_group_require_at_or_prefix: Option<bool>,
    pub bot_owner_only: Option<bool>,
    pub bot_command_prefix: Option<String>,
}

pub async fn put_settings(State(st): State<AppState>, Json(p): Json<SettingsPatch>) -> Res {
    let mut kv = BTreeMap::new();

    if let Some(v) = p.owner_qq {
        let v = v.trim().to_string();
        if !v.is_empty() && (v.len() < 5 || v.len() > 12 || !v.chars().all(|c| c.is_ascii_digit()))
        {
            return Err(bad("管理员 QQ 必须是 5-12 位数字，留空表示清除"));
        }
        kv.insert(rt::OWNER_QQ.to_string(), v);
    }

    if let Some(v) = p.llm_base_url {
        let v = v.trim().trim_end_matches('/').to_string();
        if !v.is_empty() && !(v.starts_with("http://") || v.starts_with("https://")) {
            return Err(bad("模型地址必须以 http:// 或 https:// 开头"));
        }
        kv.insert(rt::LLM_BASE_URL.to_string(), v);
    }

    if let Some(v) = p.llm_text_model {
        kv.insert(rt::LLM_TEXT_MODEL.to_string(), v.trim().to_string());
    }

    if let Some(v) = p.llm_vision_model {
        kv.insert(rt::LLM_VISION_MODEL.to_string(), v.trim().to_string());
    }

    if let Some(v) = p.llm_api_key {
        kv.insert(rt::LLM_API_KEY.to_string(), v.trim().to_string());
    }

    if let Some(list) = p.llm_categories {
        if list.len() > 20 {
            return Err(bad("自定义分类最多只能配置 20 项"));
        }
        let mut cleaned: Vec<String> = Vec::new();
        for item in list {
            let trimmed = item.trim();
            if trimmed.chars().any(char::is_control) {
                return Err(bad("分类名不能包含控制字符"));
            }
            if trimmed.chars().count() > 16 {
                return Err(bad("单个分类名不能超过 16 个字符"));
            }
            if trimmed.is_empty() || cleaned.iter().any(|existing| existing == trimmed) {
                continue;
            }
            cleaned.push(trimmed.to_string());
        }
        kv.insert(rt::LLM_CATEGORIES.to_string(), cleaned.join(","));
    }

    if let Some(v) = p.push_max_per_minute {
        if v == 0 || v > 60 {
            return Err(bad("每分钟推送上限需在 1-60 之间"));
        }
        kv.insert(rt::PUSH_MAX_PER_MINUTE.to_string(), v.to_string());
    }

    if let Some(v) = p.push_quiet_hours {
        for w in &v {
            let ok = w
                .split_once('-')
                .map(|(a, b)| is_hhmm(a) && is_hhmm(b))
                .unwrap_or(false);
            if !ok {
                return Err(bad(format!("静默时段格式应为 HH:MM-HH:MM，收到：{w}")));
            }
        }
        kv.insert(rt::PUSH_QUIET_HOURS.to_string(), v.join(","));
    }

    if let Some(v) = p.push_important_threshold {
        if !(0.0..=1.0).contains(&v) {
            return Err(bad("重要阈值需在 0-1 之间"));
        }
        kv.insert(rt::PUSH_THRESHOLD.to_string(), format!("{v:.2}"));
    }

    if let Some(v) = p.filter_mode {
        let Some(mode) = rt::normalize_filter_mode(&v) else {
            return Err(bad("过滤模式仅支持 smart 或 strict"));
        };
        kv.insert(rt::FILTER_MODE.to_string(), mode.to_string());
    }

    if let Some(v) = p.filter_min_length {
        if v > 2000 {
            return Err(bad("最短长度不能超过 2000"));
        }
        kv.insert(rt::FILTER_MIN_LENGTH.to_string(), v.to_string());
    }

    if let Some(v) = p.filter_keywords {
        kv.insert(
            rt::FILTER_KEYWORDS.to_string(),
            v.iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(","),
        );
    }

    for (key, val) in [
        (rt::BOT_ENABLED, p.bot_enabled),
        (rt::BOT_BUILTIN_COMMANDS, p.bot_builtin_commands),
        (rt::BOT_LLM_QA, p.bot_llm_qa),
        (rt::BOT_ALLOW_PRIVATE, p.bot_allow_private),
        (rt::BOT_ALLOW_GROUP, p.bot_allow_group),
        (rt::BOT_SEND_ONLY_ALLOW_GROUP, p.bot_send_only_allow_group),
        (
            rt::BOT_GROUP_REQUIRE_AT_OR_PREFIX,
            p.bot_group_require_at_or_prefix,
        ),
        (rt::BOT_OWNER_ONLY, p.bot_owner_only),
    ] {
        if let Some(v) = val {
            kv.insert(
                key.to_string(),
                if v { "true" } else { "false" }.to_string(),
            );
        }
    }

    if let Some(v) = p.bot_command_prefix {
        let Some(prefix) = rt::normalize_command_prefix(&v) else {
            return Err(bad("指令前缀长度需为 1-4 个字符，且不能包含空白或控制字符"));
        };
        kv.insert(rt::BOT_COMMAND_PREFIX.to_string(), prefix);
    }

    if kv.is_empty() {
        return Err(bad("没有需要修改的字段"));
    }

    rt::put(&st.pool, &kv)
        .await
        .map_err(|e| internal(e.to_string()))?;

    let overrides = rt::load(&st.pool)
        .await
        .map_err(|e| internal(e.to_string()))?;
    let report = hotcfg::build(&st.cfg, &overrides);
    let warning = report.error.clone();
    let hot = report.cfg;
    let push_cfg = hot.push.clone();
    let owner = hot.owner_qq.clone();
    st.set_hot(hot).await;
    st.push.lock().await.set_runtime(push_cfg, owner);

    // 从已生效的热配置快照回读来源三态，PUT 与 GET 的契约保持完全一致。
    let snap = st.snapshot().await;
    Ok(Json(json!({
        "ok": true,
        "saved": kv.keys().cloned().collect::<Vec<_>>(),
        "warning": warning,
        "editable": snap.overrides,
        "api_key_source": snap.api_key_source,
        "api_key_file_set": snap.api_key_file_set,
        "owner_qq_source": snap.owner_qq_source,
    })))
}

fn is_hhmm(s: &str) -> bool {
    let s = s.trim();
    let Some((h, m)) = s.split_once(':') else {
        return false;
    };
    if h.len() != 2 || m.len() != 2 {
        return false;
    }
    match (h.parse::<u32>(), m.parse::<u32>()) {
        (Ok(h), Ok(m)) => h < 24 && m < 60,
        _ => false,
    }
}
