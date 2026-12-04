use serde::{Deserialize, Serialize};

/// 消息中的一个片段。文本与图片可混排。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Segment {
    Text { text: String },
    Image { hash: String, url: Option<String> },
    File { name: String, size: u64 },
}

/// 归一化后的消息，所有来源最终都落到这个结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub platform: String,
    pub self_id: String,
    pub group_id: String,
    pub group_name: Option<String>,
    pub sender_id: String,
    pub sender_name: Option<String>,
    pub message_id: String,
    pub text: String,
    pub ts: i64,
    #[serde(default)]
    pub segments: Vec<Segment>,
    /// 入库后的行 id，未入库为 None。
    #[serde(default)]
    pub db_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Media {
    pub hash: String,
    pub mime: String,
    pub bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub path: String,
    pub ocr_text: Option<String>,
    pub vision_summary: Option<String>,
}

/// LLM 对一批消息的判定结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Judgement {
    #[serde(default)]
    pub important: bool,
    #[serde(default)]
    pub score: f32,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub deadline: Option<String>,
}

impl Message {
    /// 是否为群消息（group_id 非 private: 前缀）。
    pub fn is_group(&self) -> bool {
        !self.group_id.starts_with("private:")
    }
}
