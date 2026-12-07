//! 判定提示词与输出解析。

use crate::aggregate::Batch;
use crate::model::Judgement;

pub const SYSTEM: &str = "你是群消息筛选助手。给定一段时间内某个群的聊天记录，判断是否值得提醒用户。\n\
判断标准：\n\
1. 含明确的时间、地点、截止日期、任务、考试、活动、报名、集合、缴费等信息 → 重要\n\
2. 纯闲聊、表情、寒暄、无信息量的应答 → 不重要\n\
3. 不确定时倾向判为不重要，避免打扰\n\
只输出一个 JSON 对象，不要任何解释或代码块标记，字段如下：\n\
{\"important\": bool, \"score\": 0到1的小数, \"category\": \"通知|作业|考试|活动|闲聊|其他\", \"summary\": \"不超过40字的中文摘要\", \"action\": \"需要执行的动作，没有则空字符串\", \"deadline\": \"ISO8601 时间或空字符串\"}";

/// 根据自定义分类列表构造系统提示词；若未包含「闲聊」或「其他」，自动补充兜底枚举。
pub fn system_prompt(categories: &[String]) -> String {
    let mut cats = crate::runtime::normalize_categories(categories);
    if !cats.iter().any(|c| c == "闲聊") {
        cats.push("闲聊".to_string());
    }
    if !cats.iter().any(|c| c == "其他") {
        cats.push("其他".to_string());
    }
    let enum_str = cats.join("|");
    format!(
        "你是群消息筛选助手。给定一段时间内某个群的聊天记录，判断是否值得提醒用户。\n\
判断标准：\n\
1. 含明确的时间、地点、截止日期、任务、考试、活动、报名、集合、缴费等信息 → 重要\n\
2. 纯闲聊、表情、寒暄、无信息量的应答 → 不重要\n\
3. 不确定时倾向判为不重要，避免打扰\n\
只输出一个 JSON 对象，不要任何解释或代码块标记，字段如下：\n\
{{\"important\": bool, \"score\": 0到1的小数, \"category\": \"{enum_str}\", \"summary\": \"不超过40字的中文摘要\", \"action\": \"需要执行的动作，没有则空字符串\", \"deadline\": \"ISO8601 时间或空字符串\"}}"
    )
}

pub fn build_user(batch: &Batch) -> String {
    let mut s = String::new();
    s.push_str(&format!("群：{}\n", batch.group_id));
    s.push_str(&format!(
        "时间跨度：{} 毫秒\n",
        batch.ended_at - batch.started_at
    ));
    s.push_str(&format!("消息数：{}\n\n", batch.messages.len()));
    for m in &batch.messages {
        let who = m.sender_name.clone().unwrap_or_else(|| m.sender_id.clone());
        s.push_str(&format!("{who}: {}\n", m.text));
    }
    s
}

/// 容错解析：从可能带解释、围栏的文本里取出第一个完整 JSON 对象。
pub fn parse(raw: &str) -> Option<Judgement> {
    let trimmed = raw.trim();
    let body = match (trimmed.find('{'), trimmed.rfind('}')) {
        (Some(start), Some(end)) if end > start => &trimmed[start..=end],
        _ => return None,
    };

    let v: serde_json::Value = serde_json::from_str(body).ok()?;

    let important = v
        .get("important")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let score = v
        .get("score")
        .and_then(|x| x.as_f64())
        .map(|f| f as f32)
        .unwrap_or(if important { 0.8 } else { 0.1 });
    let category = v
        .get("category")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("其他")
        .to_string();
    let summary = v
        .get("summary")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let action = v
        .get("action")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let deadline = v
        .get("deadline")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    if summary.is_empty() {
        return None;
    }

    Some(Judgement {
        important,
        score,
        category,
        summary,
        action,
        deadline,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_json() {
        let raw = r#"{"important":true,"score":0.9,"category":"通知","summary":"明天10点集合","action":"带报名表","deadline":"2026-12-05T10:00"}"#;
        let j = parse(raw).unwrap();
        assert!(j.important);
        assert_eq!(j.category, "通知");
        assert_eq!(j.action.as_deref(), Some("带报名表"));
    }

    #[test]
    fn extracts_json_from_prose() {
        let raw = "判断如下：{\"important\":false,\"score\":0.1,\"category\":\"闲聊\",\"summary\":\"闲聊\"} 以上。";
        let j = parse(raw).unwrap();
        assert!(!j.important);
        assert_eq!(j.summary, "闲聊");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("抱歉，我无法判断").is_none());
    }

    #[test]
    fn system_prompt_includes_custom_categories_and_parse_accepts_them() {
        let prompt = system_prompt(&["竞赛".into(), "科研".into()]);
        assert!(prompt.contains("\"category\": \"竞赛|科研|闲聊|其他\""));

        let prompt_with_fallback = system_prompt(&["闲聊".into(), "报销".into(), "其他".into()]);
        assert!(prompt_with_fallback.contains("\"category\": \"闲聊|报销|其他\""));

        let raw = r#"{"important":true,"score":0.88,"category":"竞赛","summary":"周五前提交竞赛报名表","action":"提交报名表","deadline":""}"#;
        let j = parse(raw).unwrap();
        assert!(j.important);
        assert_eq!(j.category, "竞赛");
    }
}
