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

/// 规则优先级：exclude → include → config 关键词 → @我 → @全体 → 图片 → 附件/卡片 → 最短字数 → smart/strict 分叉。
pub fn evaluate(msg: &Message, cfg: &FilterConfig, rules: &[Rule]) -> Decision {
    let text = msg.text.as_str();
    let has_image = msg
        .segments
        .iter()
        .any(|s| matches!(s, Segment::Image { .. }))
        || text.contains("[图片");
    let has_file_seg = msg
        .segments
        .iter()
        .any(|s| matches!(s, Segment::File { .. }));
    let mention = format!("@{}", msg.self_id);

    // 1. exclude 规则：命中即丢弃（最高优先）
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
    if !msg.self_id.is_empty() && text.contains(&mention) {
        return Decision::Pass {
            reason: "mention:self".into(),
        };
    }

    // 5. 全员提醒放行（@所有人 / @全体成员 / 带边界的 @all）
    if mentions_all(text) {
        return Decision::Pass {
            reason: "mention:all".into(),
        };
    }

    // 6. 图片消息单独放行
    if has_image {
        return Decision::Pass {
            reason: "has_image".into(),
        };
    }

    // 7. 文件 / 卡片消息放行
    if has_file_seg || has_attachment_hint(text) {
        return Decision::Pass {
            reason: "has_attachment".into(),
        };
    }

    // 8. 最小长度否决（过滤「收到」「好的」「1」等短闲聊）
    if text.chars().count() < cfg.min_length {
        return Decision::Reject {
            reason: "too_short".into(),
        };
    }

    // 9. 模式分叉：smart 默认放行达标文本进聚合与 LLM 语义判定；strict 仅放行显式命中规则的消息
    if cfg.normalized_mode() == "smart" {
        Decision::Pass {
            reason: "smart:length".into(),
        }
    } else {
        Decision::Reject {
            reason: "no_rule_matched".into(),
        }
    }
}

/// 识别全员提醒：`@所有人`、`@全体成员` 与带安全边界的大小写不敏感 `@all`。
pub fn mentions_all(text: &str) -> bool {
    if text.contains("@所有人") || text.contains("@全体成员") {
        return true;
    }
    let bytes = text.as_bytes();
    for (pos, &b) in bytes.iter().enumerate() {
        if b != b'@' {
            continue;
        }
        let end = pos + 4;
        if end <= bytes.len() && bytes[pos + 1..end].eq_ignore_ascii_case(b"all") {
            let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
            let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

/// 识别 `[卡片]`、`[文件]`（含 OneBot `[文件 xxx]`）及常见文档/压缩包后缀。
pub fn has_attachment_hint(text: &str) -> bool {
    if text.contains("[卡片]") || text.contains("[文件]") || text.contains("[文件 ") {
        return true;
    }
    const EXTS: &[&[u8]] = &[
        b".pdf", b".doc", b".docx", b".ppt", b".pptx", b".xls", b".xlsx", b".zip", b".rar",
    ];
    let bytes = text.as_bytes();
    for (pos, &b) in bytes.iter().enumerate() {
        if b != b'.' {
            continue;
        }
        for ext in EXTS {
            let end = pos + ext.len();
            if end <= bytes.len()
                && bytes[pos..end].eq_ignore_ascii_case(ext)
                && (end == bytes.len() || !bytes[end].is_ascii_alphanumeric())
            {
                return true;
            }
        }
    }
    false
}

fn matches_rule(rule: &Rule, text: &str, mention: &str) -> bool {
    match rule.kind.as_str() {
        "keyword" => !rule.pattern.is_empty() && text.contains(rule.pattern.as_str()),
        "mention" => mention != "@" && text.contains(mention),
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
            mode: "smart".into(),
            group_allow: vec![],
            keywords: vec!["通知".into(), "作业".into()],
            min_length: 8,
            min_image_bytes: 0,
        }
    }

    fn strict_cfg() -> FilterConfig {
        FilterConfig {
            mode: "strict".into(),
            ..cfg()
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
        let d = evaluate(&msg("今晚作业截止"), &cfg(), &[]);
        assert_eq!(
            d,
            Decision::Pass {
                reason: "config:keyword".into()
            }
        );
    }

    #[test]
    fn short_chat_rejected_in_both_modes() {
        for text in ["hhh", "收到", "好的", "1"] {
            let d = evaluate(&msg(text), &cfg(), &[]);
            assert_eq!(
                d,
                Decision::Reject {
                    reason: "too_short".into()
                }
            );
            assert!(!evaluate(&msg(text), &strict_cfg(), &[]).is_pass());
        }
    }

    #[test]
    fn smart_passes_long_message_while_strict_rejects() {
        let long_text = "明天下午两点在主楼大厅举行学术交流会，请准时参加";
        assert_eq!(
            evaluate(&msg(long_text), &cfg(), &[]),
            Decision::Pass {
                reason: "smart:length".into()
            }
        );
        assert_eq!(
            evaluate(&msg(long_text), &strict_cfg(), &[]),
            Decision::Reject {
                reason: "no_rule_matched".into()
            }
        );
    }

    #[test]
    fn exclude_rule_wins_even_in_smart_mode() {
        let rules = vec![Rule {
            id: 1,
            kind: "keyword".into(),
            pattern: "广告".into(),
            action: "exclude".into(),
            priority: 100,
            enabled: 1,
        }];
        let d = evaluate(
            &msg("这是一条很长的群发广告促销信息请勿轻信"),
            &cfg(),
            &rules,
        );
        assert_eq!(
            d,
            Decision::Reject {
                reason: "exclude:keyword".into()
            }
        );

        let kw_rules = vec![Rule {
            id: 2,
            kind: "keyword".into(),
            pattern: "作业".into(),
            action: "exclude".into(),
            priority: 100,
            enabled: 1,
        }];
        assert!(!evaluate(&msg("今晚作业截止"), &cfg(), &kw_rules).is_pass());
    }

    #[test]
    fn mention_self_and_mention_all_boundaries() {
        assert_eq!(
            evaluate(&msg("@888 请看"), &cfg(), &[]),
            Decision::Pass {
                reason: "mention:self".into()
            }
        );

        for hit in ["@所有人 开会", "请@全体成员注意", "@ALL 集合", "请@all尽快"] {
            assert_eq!(
                evaluate(&msg(hit), &cfg(), &[]),
                Decision::Pass {
                    reason: "mention:all".into()
                },
                "应放行：{hit}"
            );
        }

        // 邮箱与英文单词内的 @all 不得误杀
        assert!(!mentions_all("foo@allstate.com"));
        assert!(!mentions_all("a@all"));
        assert!(!mentions_all("@allow"));
        for short_false_pos in ["a@all", "@allow"] {
            assert_eq!(
                evaluate(&msg(short_false_pos), &cfg(), &[]),
                Decision::Reject {
                    reason: "too_short".into()
                },
                "不应误判为 @all：{short_false_pos}"
            );
        }
        assert_eq!(
            evaluate(&msg("联系 foo@allstate.com 咨询"), &strict_cfg(), &[]),
            Decision::Reject {
                reason: "no_rule_matched".into()
            }
        );
    }

    #[test]
    fn image_card_and_attachment_extensions_pass() {
        assert_eq!(
            evaluate(&msg("[图片 md5=abc]"), &cfg(), &[]),
            Decision::Pass {
                reason: "has_image".into()
            }
        );

        for att in ["[卡片]", "[文件]", "实验.pptx", "方案.PDF", "归档.zip"] {
            assert_eq!(
                evaluate(&msg(att), &cfg(), &[]),
                Decision::Pass {
                    reason: "has_attachment".into()
                },
                "附件/卡片应放行：{att}"
            );
        }

        // 后缀后若紧跟 ASCII 字母或数字，不算扩展名命中
        assert!(!evaluate(&msg("a.pdfs"), &cfg(), &[]).is_pass());
        assert!(!evaluate(&msg("a.doc2"), &cfg(), &[]).is_pass());
    }
}
