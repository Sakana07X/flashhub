//! 规则链：决定一条消息是否值得进入 LLM 判定。

use crate::config::FilterConfig;
use crate::model::{Message, Segment};
use crate::rules::Rule;
use regex::Regex;

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Pass { reason: String },
    Reject { reason: String },
}

impl Decision {
    pub fn is_pass(&self) -> bool {
        matches!(self, Decision::Pass { .. })
    }

    pub fn reason(&self) -> &str {
        match self {
            Decision::Pass { reason } | Decision::Reject { reason } => reason,
        }
    }
}

/// 规则优先级：exclude 先否决，include 命中即通过，最后看最小长度。
pub fn evaluate(msg: &Message, cfg: &FilterConfig, rules: &[Rule]) -> Decision {
    let text = msg.text.as_str();
    let has_image = msg
        .segments
        .iter()
        .any(|s| matches!(s, Segment::Image { .. }));
    let mention = format!("@{}", msg.self_id);

    // 1. exclude 规则：命中即丢弃
    for rule in rules.iter().filter(|r| r.is_enabled() && !r.is_include()) {
        if matches_rule(rule, text, &mention) {
            return Decision::Reject {
                reason: format!("exclude:{}", rule.kind),
            };
        }
    }

    // 2. include 规则：命中即通过
    for rule in rules.iter().filter(|r| r.is_enabled() && r.is_include()) {
        if matches_rule(rule, text, &mention) {
            return Decision::Pass {
                reason: format!("include:{}", rule.kind),
            };
        }
    }

    // 3. 配置关键词
    for kw in &cfg.keywords {
        if !kw.is_empty() && text.contains(kw.as_str()) {
            return Decision::Pass {
                reason: "config:keyword".into(),
            };
        }
    }

    // 4. @我
    if text.contains(&mention) {
        return Decision::Pass {
            reason: "mention:self".into(),
        };
    }

    // 5. 图片消息单独放行（图片要等 M3.5 处理）
    if has_image {
        return Decision::Pass {
            reason: "has_image".into(),
        };
    }

    // 6. 最小长度
    if text.chars().count() < cfg.min_length {
        return Decision::Reject {
            reason: "too_short".into(),
        };
    }

    Decision::Reject {
        reason: "no_rule_matched".into(),
    }
}

fn matches_rule(rule: &Rule, text: &str, mention: &str) -> bool {
    match rule.kind.as_str() {
        "keyword" => !rule.pattern.is_empty() && text.contains(rule.pattern.as_str()),
        "mention" => text.contains(mention),
        "regex" => match Regex::new(&rule.pattern) {
            Ok(re) => re.is_match(text),
            Err(_) => false,
        },
        "min_length" => text.chars().count() >= rule.pattern.parse::<usize>().unwrap_or(0),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Message;

    fn cfg() -> FilterConfig {
        FilterConfig {
            group_allow: vec![],
            keywords: vec!["通知".into(), "作业".into()],
            min_length: 8,
            min_image_bytes: 0,
        }
    }

    fn msg(text: &str) -> Message {
        Message {
            platform: "qq".into(),
            self_id: "888".into(),
            group_id: "1".into(),
            group_name: None,
            sender_id: "2".into(),
            sender_name: None,
            message_id: "3".into(),
            text: text.into(),
            ts: 0,
            segments: vec![],
            db_id: None,
        }
    }

    #[test]
    fn keyword_passes() {
        assert!(evaluate(&msg("今晚作业截止"), &cfg(), &[]).is_pass());
    }

    #[test]
    fn short_chat_rejected() {
        assert!(!evaluate(&msg("hhh"), &cfg(), &[]).is_pass());
    }

    #[test]
    fn long_chat_without_keyword_rejected() {
        assert!(!evaluate(&msg("今天中午吃什么好呢大家说说看"), &cfg(), &[]).is_pass());
    }

    #[test]
    fn exclude_rule_wins() {
        let rules = vec![Rule {
            id: 1,
            kind: "keyword".into(),
            pattern: "作业".into(),
            action: "exclude".into(),
            priority: 100,
            enabled: 1,
        }];
        assert!(!evaluate(&msg("今晚作业截止"), &cfg(), &rules).is_pass());
    }
}
