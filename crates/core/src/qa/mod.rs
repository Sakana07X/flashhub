//! 问答：主人私聊或群内发消息即触发，装配角色卡 + 上下文后交给 LLM。
use crate::config::QaConfig;
use crate::llm::client::LlmClient;
use crate::onebot::api::OneBotHttp;
use crate::onebot::event::{flatten_message, Event};
use crate::persona::{render, select};
use serde_json::Value;
use sqlx::SqlitePool;

pub mod conv;

/// 清空当前会话上下文。
pub const RESET: &str = "/reset";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyTarget {
    Private(String),
    Group(String),
}

#[derive(Debug, Clone)]
pub struct QaMessage {
    /// 会话键：qq:{self_id}:{private|group}:{id}
    pub conv_key: String,
    pub platform: String,
    pub account: String,
    pub user_text: String,
    pub target: ReplyTarget,
    pub is_reset: bool,
}

#[derive(Debug, Clone)]
pub struct QaOutcome {
    pub persona_id: String,
    pub reply: String,
}

/// 消息里是否带真实文字段（纯图片、表情、@ 不算提问）。
fn has_text(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(segs) => segs.iter().any(|seg| {
            seg.get("type").and_then(|v| v.as_str()) == Some("text")
                && seg
                    .get("data")
                    .and_then(|d| d.get("text"))
                    .and_then(|v| v.as_str())
                    .map(|t| !t.trim().is_empty())
                    .unwrap_or(false)
        }),
        _ => false,
    }
}

/// 判定这条事件是否由问答接管：interactive 账号 + 主人本人 + 非空文本。
pub fn pick(ev: &Event, role: &str, owner_qq: &str) -> Option<QaMessage> {
    if role != "interactive" {
        return None;
    }
    let Event::Message(m) = ev else {
        return None;
    };
    if m.user_id.to_string() != owner_qq.trim() {
        return None;
    }
    if !has_text(&m.message) {
        return None;
    }
    let (raw, _images) = flatten_message(&m.message);
    let text = raw.trim().to_string();
    if text.is_empty() {
        return None;
    }
    let platform = "qq".to_string();
    let account = m.self_id.to_string();
    let (scope, key, target) = if m.is_group() {
        let gid = m.group_id?;
        (
            "group",
            gid.to_string(),
            ReplyTarget::Group(gid.to_string()),
        )
    } else {
        (
            "private",
            m.user_id.to_string(),
            ReplyTarget::Private(m.user_id.to_string()),
        )
    };
    Some(QaMessage {
        conv_key: format!("{platform}:{account}:{scope}:{key}"),
        platform,
        account,
        is_reset: text == RESET,
        user_text: text,
        target,
    })
}

pub async fn send_text(
    api: &OneBotHttp,
    target: &ReplyTarget,
    text: &str,
) -> anyhow::Result<Option<i64>> {
    match target {
        ReplyTarget::Private(uid) => api.send_private_msg_id(uid, text).await,
        ReplyTarget::Group(gid) => api.send_group_msg_id(gid, text).await,
    }
}

impl ReplyTarget {
    /// 审计用标识：private:123 / group:456。
    pub fn as_key(&self) -> String {
        match self {
            ReplyTarget::Private(uid) => format!("private:{uid}"),
            ReplyTarget::Group(gid) => format!("group:{gid}"),
        }
    }
}

/// 发送并把结果写进出站审计表，失败仍向上传播。
async fn send_and_log(
    pool: &SqlitePool,
    api: &OneBotHttp,
    target: &ReplyTarget,
    text: &str,
) -> anyhow::Result<Option<i64>> {
    let r = send_text(api, target, text).await;
    let key = target.as_key();
    match &r {
        Ok(id) => {
            let _ = crate::outbound::record(pool, "qa", &key, text, Ok(*id)).await;
        }
        Err(e) => {
            let msg = e.to_string();
            let _ = crate::outbound::record(pool, "qa", &key, text, Err(msg)).await;
        }
    }
    r
}

/// 完整一轮：/reset 清空；否则选角色卡 → 取历史 → 调模型 → 落库 → 回发。
pub async fn answer(
    pool: &SqlitePool,
    llm: &LlmClient,
    api: &OneBotHttp,
    cfg: &QaConfig,
    q: &QaMessage,
) -> anyhow::Result<QaOutcome> {
    if q.is_reset {
        let n = conv::clear(pool, &q.conv_key).await?;
        let reply = format!("上下文已清空（{n} 条）");
        send_and_log(pool, api, &q.target, &reply).await?;
        return Ok(QaOutcome {
            persona_id: String::new(),
            reply,
        });
    }

    let persona = select::resolve(pool, &q.platform, &q.account, &q.conv_key).await?;
    let rounds = cfg.context_rounds.max(1);
    let history = conv::recent(pool, &q.conv_key, rounds * 2).await?;
    let turns = render::assemble(&persona, &history, &q.user_text);

    let reply = match llm.chat_turns(&turns).await {
        Ok(r) => r,
        Err(e) => match persona
            .custom_error_message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(msg) => msg.to_string(),
            None => return Err(e),
        },
    };

    conv::append(pool, &q.conv_key, "user", &q.user_text).await?;
    conv::append(pool, &q.conv_key, "assistant", &reply).await?;
    conv::trim(pool, &q.conv_key, (rounds * 4) as i64).await?;
    send_and_log(pool, api, &q.target, &reply).await?;

    Ok(QaOutcome {
        persona_id: persona.persona_id.clone(),
        reply,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(json: &str) -> Event {
        serde_json::from_str(json).expect("事件 JSON 应能解析")
    }

    const PRIVATE: &str = r#"{"post_type":"message","message_type":"private","self_id":200000000,"user_id":100000000,"message":[{"type":"text","data":{"text":"在吗"}}]}"#;
    const GROUP: &str = r#"{"post_type":"message","message_type":"group","self_id":200000000,"user_id":100000000,"group_id":555001,"message":[{"type":"text","data":{"text":"今天开会"}}]}"#;

    #[test]
    fn pick_requires_interactive_role() {
        assert!(pick(&ev(PRIVATE), "readonly", "100000000").is_none());
    }

    #[test]
    fn pick_requires_owner() {
        assert!(pick(&ev(PRIVATE), "interactive", "999999").is_none());
    }

    #[test]
    fn pick_private_builds_key_and_target() {
        let q = pick(&ev(PRIVATE), "interactive", "100000000").expect("应接管");
        assert_eq!(q.conv_key, "qq:200000000:private:100000000");
        assert_eq!(q.target, ReplyTarget::Private("100000000".into()));
        assert_eq!(q.user_text, "在吗");
        assert!(!q.is_reset);
    }

    #[test]
    fn pick_group_builds_key_and_target() {
        let q = pick(&ev(GROUP), "interactive", "100000000").expect("应接管");
        assert_eq!(q.conv_key, "qq:200000000:group:555001");
        assert_eq!(q.target, ReplyTarget::Group("555001".into()));
    }

    #[test]
    fn pick_marks_reset() {
        let json = PRIVATE.replace("在吗", "/reset");
        let q = pick(&ev(&json), "interactive", "100000000").expect("应接管");
        assert!(q.is_reset);
    }

    #[test]
    fn pick_skips_empty_text() {
        let json = r#"{"post_type":"message","message_type":"private","self_id":200000000,"user_id":100000000,"message":[{"type":"image","data":{"file":"a.jpg"}}]}"#;
        assert!(pick(&ev(json), "interactive", "100000000").is_none());
    }
}
