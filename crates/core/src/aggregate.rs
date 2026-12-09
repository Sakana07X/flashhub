//! 时间窗聚合：同来源的消息在一段时间内合并成一批，交给 LLM 一次判断。

use crate::model::Message;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Batch {
    pub group_id: String,
    pub group_name: Option<String>,
    pub platform: String,
    pub messages: Vec<Message>,
    pub started_at: i64,
    pub ended_at: i64,
}

fn non_empty_group_name(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl Batch {
    pub fn joined_text(&self) -> String {
        self.messages
            .iter()
            .map(|m| {
                let who = m.sender_name.clone().unwrap_or_else(|| m.sender_id.clone());
                format!("{who}: {}", m.text)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

struct Window {
    batch: Batch,
}

pub struct Aggregator {
    span_ms: i64,
    windows: HashMap<String, Window>,
}

impl Aggregator {
    pub fn new(span_ms: i64) -> Self {
        Self {
            span_ms: span_ms.max(0),
            windows: HashMap::new(),
        }
    }

    /// 收下一条消息；若该来源的旧窗口已超时，先返回它。
    pub fn push(&mut self, msg: Message, now: i64) -> Option<Batch> {
        let key = msg.group_id.clone();
        let mut flushed = None;

        if let Some(w) = self.windows.get(&key)
            && now - w.batch.ended_at > self.span_ms
            && let Some(old) = self.windows.remove(&key)
        {
            flushed = Some(old.batch);
        }

        match self.windows.get_mut(&key) {
            Some(w) => {
                if w.batch
                    .group_name
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                    && let Some(name) = non_empty_group_name(msg.group_name.as_deref())
                {
                    w.batch.group_name = Some(name);
                }
                w.batch.messages.push(msg);
                w.batch.ended_at = now;
            }
            None => {
                let batch = Batch {
                    group_id: msg.group_id.clone(),
                    group_name: non_empty_group_name(msg.group_name.as_deref()),
                    platform: msg.platform.clone(),
                    started_at: now,
                    ended_at: now,
                    messages: vec![msg],
                };
                self.windows.insert(key, Window { batch });
            }
        }

        flushed
    }

    /// 取出所有已超时的窗口。
    pub fn flush_expired(&mut self, now: i64) -> Vec<Batch> {
        let mut out = Vec::new();
        let expired: Vec<String> = self
            .windows
            .iter()
            .filter(|(_, w)| now - w.batch.ended_at > self.span_ms)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            if let Some(w) = self.windows.remove(&k) {
                out.push(w.batch);
            }
        }
        out
    }

    /// 进程退出前取出全部。
    pub fn flush_all(&mut self) -> Vec<Batch> {
        let keys: Vec<String> = self.windows.keys().cloned().collect();
        let mut out = Vec::new();
        for k in keys {
            if let Some(w) = self.windows.remove(&k) {
                out.push(w.batch);
            }
        }
        out
    }

    pub fn pending(&self) -> usize {
        self.windows.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(group: &str, text: &str) -> Message {
        Message {
            platform: "qq".into(),
            self_id: "888".into(),
            group_id: group.into(),
            group_name: None,
            sender_id: "1".into(),
            sender_name: Some("张三".into()),
            message_id: text.into(),
            text: text.into(),
            ts: 0,
            segments: vec![],
            db_id: None,
        }
    }

    #[test]
    fn merges_within_window() {
        let mut a = Aggregator::new(1000);
        assert!(a.push(msg("g1", "a"), 0).is_none());
        assert!(a.push(msg("g1", "b"), 500).is_none());
        let batches = a.flush_all();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].messages.len(), 2);
    }

    #[test]
    fn flushes_when_exceeded() {
        let mut a = Aggregator::new(1000);
        a.push(msg("g1", "a"), 0);
        let flushed = a.push(msg("g1", "b"), 2000);
        assert!(flushed.is_some());
        assert_eq!(flushed.unwrap().messages.len(), 1);
    }

    #[test]
    fn separates_groups() {
        let mut a = Aggregator::new(1000);
        a.push(msg("g1", "a"), 0);
        a.push(msg("g2", "b"), 100);
        let batches = a.flush_all();
        assert_eq!(batches.len(), 2);
    }

    #[test]
    fn fills_group_name_from_later_message_when_initial_missing() {
        let mut a = Aggregator::new(1000);
        a.push(msg("g1", "a"), 0);
        let mut second = msg("g1", "b");
        second.group_name = Some("  计算机学院通知群 ".into());
        a.push(second, 200);
        let batches = a.flush_all();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].group_name.as_deref(), Some("计算机学院通知群"));
    }
}
