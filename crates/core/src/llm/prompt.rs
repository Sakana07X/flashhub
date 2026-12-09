//! 判定提示词与输出解析。

use crate::aggregate::Batch;
use crate::model::Judgement;

pub const SYSTEM: &str = "你是群消息筛选助手。给定一段时间内某个群的聊天记录，判断是否值得提醒用户。\n\
判断标准：\n\
1. 含明确的时间、地点、截止日期、任务、考试、活动、报名、集合、缴费等信息 → 重要\n\
2. 纯闲聊、表情、寒暄、无信息量的应答 → 不重要\n\
3. 不确定时倾向判为不重要，避免打扰\n\
4. 若消息含「今天晚上7点」「明后天上午9点」「本周五前」等相对时间，请结合输入中的「参考时间」换算为带时区偏移的 ISO8601 格式填入 `deadline`（无截止时间则填空字符串）\n\
只输出一个 JSON 对象，不要任何解释或代码块标记，字段如下：\n\
{\"important\": bool, \"score\": 0到1的小数, \"category\": \"通知|作业|考试|活动|闲聊|其他\", \"summary\": \"不超过40字的中文摘要\", \"action\": \"需要执行的动作，没有则空字符串\", \"deadline\": \"带时区偏移的ISO8601时间或空字符串\"}";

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
4. 若消息含「今天晚上7点」「明后天上午9点」「本周五前」等相对时间，请结合输入中的「参考时间」换算为带时区偏移的 ISO8601 格式填入 `deadline`（无截止时间则填空字符串）\n\
只输出一个 JSON 对象，不要任何解释或代码块标记，字段如下：\n\
{{\"important\": bool, \"score\": 0到1的小数, \"category\": \"{enum_str}\", \"summary\": \"不超过40字的中文摘要\", \"action\": \"需要执行的动作，没有则空字符串\", \"deadline\": \"带时区偏移的ISO8601时间或空字符串\"}}"
    )
}

/// Howard Hinnant `civil_from_days`：将 Unix 纪元（1970-01-01）起的天数换算为 `(年, 月, 日)`。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

fn weekday_cn(days_since_epoch: i64) -> &'static str {
    match (days_since_epoch + 4).rem_euclid(7) {
        0 => "周日",
        1 => "周一",
        2 => "周二",
        3 => "周三",
        4 => "周四",
        5 => "周五",
        _ => "周六",
    }
}

fn local_parts(utc_ms: i64, tz_offset_minutes: i32) -> (i64, u32, u32, u32, u32, &'static str) {
    let local_secs = utc_ms.div_euclid(1000) + (tz_offset_minutes as i64) * 60;
    let days = local_secs.div_euclid(86_400);
    let sec_of_day = local_secs.rem_euclid(86_400);
    let hour = (sec_of_day / 3600) as u32;
    let minute = ((sec_of_day % 3600) / 60) as u32;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, hour, minute, weekday_cn(days))
}

/// 将 UTC 毫秒时间戳格式化为本地日期时间与星期，例如 `2026-12-09 15:22 (周三, UTC+08:00)`。
pub fn format_local_datetime(utc_ms: i64, tz_offset_minutes: i32) -> String {
    let (year, month, day, hour, minute, wd) = local_parts(utc_ms, tz_offset_minutes);
    let sign = if tz_offset_minutes >= 0 { '+' } else { '-' };
    let abs_min = tz_offset_minutes.unsigned_abs();
    let tz_h = abs_min / 60;
    let tz_m = abs_min % 60;
    format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} ({wd}, UTC{sign}{tz_h:02}:{tz_m:02})"
    )
}

/// 将 UTC 毫秒时间戳格式化为本地 `HH:MM`。
pub fn format_local_hhmm(utc_ms: i64, tz_offset_minutes: i32) -> String {
    let (_, _, _, hour, minute, _) = local_parts(utc_ms, tz_offset_minutes);
    format!("{hour:02}:{minute:02}")
}

/// 构造带真实群名与本地参考时间的判定用户输入文本。
pub fn build_user_with_context(
    batch: &Batch,
    tz_offset_minutes: i32,
    reference_ms: Option<i64>,
) -> String {
    let mut s = String::new();
    let group_name = batch
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .or_else(|| {
            batch.messages.iter().find_map(|m| {
                m.group_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
            })
        });
    match group_name {
        Some(name) if name != batch.group_id => {
            s.push_str(&format!("群：{name} ({})\n", batch.group_id));
        }
        _ => {
            s.push_str(&format!("群：{}\n", batch.group_id));
        }
    }

    let ref_ts = reference_ms.filter(|&t| t > 0).or_else(|| {
        batch
            .messages
            .iter()
            .rev()
            .find_map(|m| (m.ts > 0).then_some(m.ts))
    });
    if let Some(ts) = ref_ts {
        s.push_str(&format!(
            "参考时间：{}\n",
            format_local_datetime(ts, tz_offset_minutes)
        ));
    }

    s.push_str(&format!(
        "时间跨度：{} 毫秒\n",
        (batch.ended_at - batch.started_at).max(0)
    ));
    s.push_str(&format!("消息数：{}\n\n", batch.messages.len()));
    for m in &batch.messages {
        let who = m.sender_name.clone().unwrap_or_else(|| m.sender_id.clone());
        if m.ts > 0 {
            let hhmm = format_local_hhmm(m.ts, tz_offset_minutes);
            s.push_str(&format!("[{hhmm}] {who}: {}\n", m.text));
        } else {
            s.push_str(&format!("{who}: {}\n", m.text));
        }
    }
    s
}

pub fn build_user(batch: &Batch) -> String {
    build_user_with_context(batch, 480, None)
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
        assert!(prompt.contains("参考时间"));
        assert!(prompt.contains("ISO8601"));
    }

    #[test]
    fn formats_leap_year_cross_day_and_weekday() {
        // 2024-02-29 18:30:00 UTC (闰年) -> UTC+08:00 为 2024-03-01 02:30 (周五)
        let utc_2024_02_29_1830 = 1_709_231_400_000_i64;
        assert_eq!(
            format_local_datetime(utc_2024_02_29_1830, 0),
            "2024-02-29 18:30 (周四, UTC+00:00)"
        );
        assert_eq!(
            format_local_datetime(utc_2024_02_29_1830, 480),
            "2024-03-01 02:30 (周五, UTC+08:00)"
        );
        // UTC-05:00 下 2024-03-01 01:15 UTC 回退至 2024-02-29 20:15 (周四)
        let utc_2024_03_01_0115 = 1_709_255_700_000_i64;
        assert_eq!(
            format_local_datetime(utc_2024_03_01_0115, -300),
            "2024-02-29 20:15 (周四, UTC-05:00)"
        );
    }

    #[test]
    fn build_user_with_context_injects_group_name_reference_time_and_hhmm() {
        use crate::model::Message;
        let t1 = 1_796_800_920_000_i64; // 2026-12-09 07:22:00 UTC -> 15:22 UTC+08:00 (周三)
        let batch = Batch {
            group_id: "12345@chatroom".into(),
            group_name: Some("研究生教务通知群".into()),
            platform: "wechat".into(),
            started_at: t1,
            ended_at: t1 + 60_000,
            messages: vec![
                Message {
                    platform: "wechat".into(),
                    self_id: "me".into(),
                    group_id: "12345@chatroom".into(),
                    group_name: Some("研究生教务通知群".into()),
                    sender_id: "u1".into(),
                    sender_name: Some("张老师".into()),
                    message_id: "m1".into(),
                    text: "今晚7点提交开题报告".into(),
                    ts: t1,
                    segments: vec![],
                    db_id: Some(1),
                },
                Message {
                    platform: "wechat".into(),
                    self_id: "me".into(),
                    group_id: "12345@chatroom".into(),
                    group_name: None,
                    sender_id: "u2".into(),
                    sender_name: None,
                    message_id: "m2".into(),
                    text: "收到".into(),
                    ts: 0,
                    segments: vec![],
                    db_id: Some(2),
                },
            ],
        };
        let rendered = build_user_with_context(&batch, 480, None);
        assert!(rendered.contains("群：研究生教务通知群 (12345@chatroom)\n"));
        assert!(rendered.contains("参考时间：2026-12-09 15:22 (周三, UTC+08:00)\n"));
        assert!(rendered.contains("[15:22] 张老师: 今晚7点提交开题报告\n"));
        assert!(rendered.contains("\nu2: 收到\n"));
    }
}
