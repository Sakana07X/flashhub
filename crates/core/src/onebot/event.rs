//! OneBot v11 事件的最小可用子集。

use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "post_type", rename_all = "snake_case")]
pub enum Event {
    Message(MessageEvent),
    Notice(Value),
    MetaEvent(MetaEvent),
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MetaEvent {
    #[serde(default)]
    pub meta_event_type: String,
    #[serde(default)]
    pub self_id: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MessageEvent {
    #[serde(default)]
    pub message_type: String,
    #[serde(default)]
    pub message_id: Option<Value>,
    #[serde(default)]
    pub group_id: Option<i64>,
    #[serde(default)]
    pub user_id: i64,
    #[serde(default)]
    pub self_id: i64,
    #[serde(default)]
    pub message: Value,
    #[serde(default)]
    pub raw_message: String,
    #[serde(default)]
    pub time: i64,
    #[serde(default)]
    pub sender: Sender,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Sender {
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub card: Option<String>,
}

impl Sender {
    pub fn display_name(&self) -> Option<String> {
        self.card
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.nickname.clone())
    }
}

impl MessageEvent {
    pub fn id_string(&self) -> String {
        match &self.message_id {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    }

    pub fn is_group(&self) -> bool {
        self.message_type == "group" && self.group_id.is_some()
    }
}

/// 把 OneBot 的 message 字段（字符串或段数组）压平成纯文本 + 图片信息。
pub fn flatten_message(value: &Value) -> (String, Vec<(String, Option<String>)>) {
    let mut text = String::new();
    let mut images: Vec<(String, Option<String>)> = Vec::new();

    match value {
        Value::String(s) => text.push_str(s),
        Value::Array(segments) => {
            for seg in segments {
                let ty = seg.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let data = seg.get("data").cloned().unwrap_or(Value::Null);
                match ty {
                    "text" => {
                        if let Some(t) = data.get("text").and_then(|v| v.as_str()) {
                            text.push_str(t);
                        }
                    }
                    "image" => {
                        let url = data
                            .get("url")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let file = data
                            .get("file")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        images.push((file, url));
                        text.push_str("[图片]");
                    }
                    "file" => {
                        let name = data
                            .get("file")
                            .or_else(|| data.get("name"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        text.push_str(&format!("[文件 {name}]"));
                    }
                    "at" => {
                        if let Some(qq) = data.get("qq") {
                            text.push_str(&format!("@{qq}"));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }

    (text.trim().to_string(), images)
}
