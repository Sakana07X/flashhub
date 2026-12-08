//! 微信 4.2.x 消息解码：纯 Rust zstd 解压、群聊发送人剥离与基础消息类型映射。

use std::collections::HashMap;
use std::io::Read;

use flash_hub_core::model::Segment;
use ruzstd::decoding::StreamingDecoder;

use crate::schema::RawMsgRow;
use crate::schema::contact::ContactBook;

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const MAX_DECOMPRESSED_BYTES: usize = 4 * 1024 * 1024;

/// 归一化后的微信消息（准备序列化入 `outbox` → `POST /api/ingest`）。
#[derive(Debug, Clone)]
pub struct DecodedWxMessage {
    pub local_id: i64,
    pub scope: &'static str, // "group" | "private"
    pub external_id: String,
    pub chat_name: Option<String>,
    pub sender_id: String,
    pub sender_name: Option<String>,
    pub text: String,
    pub ts_ms: i64,
    pub segments: Vec<Segment>,
}

/// 判断字节切片是否带 zstd 魔数并使用纯 Rust `ruzstd` 解压；否则回退原文。
pub fn decode_content_bytes(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if raw.len() >= 4
        && raw[..4] == ZSTD_MAGIC
        && let Ok(mut decoder) = StreamingDecoder::new(raw)
    {
        let mut out = Vec::new();
        let mut limited = (&mut decoder).take((MAX_DECOMPRESSED_BYTES + 1) as u64);
        if limited.read_to_end(&mut out).is_ok() {
            if out.len() > MAX_DECOMPRESSED_BYTES {
                out.truncate(MAX_DECOMPRESSED_BYTES);
            }
            return String::from_utf8_lossy(&out)
                .trim_end_matches('\0')
                .to_string();
        }
    }
    String::from_utf8_lossy(raw)
        .trim_end_matches('\0')
        .to_string()
}

/// 剥离群聊正文前导 `<wxid>:\n`，返回 `(Some(sender_wxid), body)`。
pub fn strip_group_sender_prefix(text: &str) -> (Option<String>, &str) {
    let Some(idx) = text.find(":\n") else {
        return (None, text);
    };
    let prefix = &text[..idx];
    if !prefix.is_empty() && prefix.len() <= 64 && !prefix.chars().any(char::is_whitespace) {
        return (Some(prefix.to_string()), &text[idx + 2..]);
    }
    (None, text)
}

/// 从 XML `appmsg` 卡片提取 `<title>...</title>` 并做基础实体反转义。
pub fn extract_xml_title(xml: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let start_tag = lower.find("<title>")?;
    let after_start = &xml[start_tag + 7..];
    let after_lower = &lower[start_tag + 7..];
    let end_rel = after_lower.find("</title>")?;
    let mut inner = after_start[..end_rel].trim();

    if let Some(stripped) = inner.strip_prefix("<![CDATA[")
        && let Some(cdata_end) = stripped.find("]]>")
    {
        inner = stripped[..cdata_end].trim();
    }

    let unescaped = inner
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");
    let clean = unescaped.trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

/// 解码单条 `Msg_<md5>` 原始行为可入库的 `DecodedWxMessage`；需跳过（如系统消息或空文本）返回 `None`。
pub fn decode_raw_row(
    row: &RawMsgRow,
    chat_username: &str,
    contacts: &ContactBook,
    name2id: &HashMap<i64, String>,
) -> Option<DecodedWxMessage> {
    let real_type = (row.local_type as u64) & 0xFFFF_FFFF;
    if real_type == 10000 {
        return None;
    }

    let is_group = chat_username.ends_with("@chatroom");
    let scope = if is_group { "group" } else { "private" };

    // 优先取 compress_content，空则取 message_content
    let raw_bytes = if !row.compress_content.is_empty() {
        &row.compress_content
    } else {
        &row.message_content
    };
    let decoded_full = decode_content_bytes(raw_bytes);

    let (prefix_sender, body_after_prefix) = if is_group {
        strip_group_sender_prefix(&decoded_full)
    } else {
        (None, decoded_full.as_str())
    };

    let sender_id = prefix_sender
        .or_else(|| {
            row.real_sender_id
                .and_then(|rid| name2id.get(&rid).cloned())
        })
        .unwrap_or_else(|| {
            if is_group {
                "unknown".to_string()
            } else {
                chat_username.to_string()
            }
        });

    let sender_name = contacts.display_name(&sender_id).map(str::to_string);
    let chat_name = contacts.display_name(chat_username).map(str::to_string);

    let (text, segments) = match real_type {
        1 => {
            let trimmed = body_after_prefix.trim();
            if trimmed.is_empty() {
                return None;
            }
            (
                trimmed.to_string(),
                vec![Segment::Text {
                    text: trimmed.to_string(),
                }],
            )
        }
        3 => (
            "[图片]".to_string(),
            vec![Segment::Image {
                hash: String::new(),
                url: None,
            }],
        ),
        34 => ("[语音]".to_string(), Vec::new()),
        43 => ("[视频]".to_string(), Vec::new()),
        49 => {
            let txt = if let Some(title) = extract_xml_title(body_after_prefix) {
                format!("[卡片] {title}")
            } else {
                "[卡片消息]".to_string()
            };
            (txt, Vec::new())
        }
        _ => {
            let txt = body_after_prefix.trim();
            if txt.is_empty() {
                (format!("[消息类型 {real_type}]"), Vec::new())
            } else {
                (txt.to_string(), Vec::new())
            }
        }
    };

    // 微信 create_time 常见为秒级（< 10^12），统一换算为 UTC 毫秒
    let ts_ms = if row.create_time < 1_000_000_000_000 {
        row.create_time.saturating_mul(1000)
    } else {
        row.create_time
    };

    Some(DecodedWxMessage {
        local_id: row.local_id,
        scope,
        external_id: chat_username.to_string(),
        chat_name,
        sender_id,
        sender_name,
        text,
        ts_ms,
        segments,
    })
}
