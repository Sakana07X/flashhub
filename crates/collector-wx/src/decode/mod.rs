//! 微信 4.2.x 消息解码：纯 Rust zstd 解压、群聊发送人剥离与 C5 富媒体 XML 深度解析。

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

/// 单遍 XML 实体反转义，避免 `&amp;lt;` 被二次还原成 `<`。
pub fn unescape_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx..];
        if let Some(semi_idx) = after_amp.find(';')
            && semi_idx <= 12
        {
            let entity = &after_amp[1..semi_idx];
            let decoded_char = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded_char {
                out.push(ch);
                rest = &after_amp[semi_idx + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after_amp[1..];
    }
    out.push_str(rest);
    out
}

fn unwrap_cdata_and_unescape(raw: &str) -> String {
    let inner = raw.trim();
    if let Some(stripped) = inner.strip_prefix("<![CDATA[") {
        if let Some(cdata_end) = stripped.find("]]>") {
            return stripped[..cdata_end].trim().to_string();
        }
        return stripped.trim().to_string();
    }
    unescape_xml_entities(inner).trim().to_string()
}

/// ASCII 大小写不敏感查找 XML 标签内容（支持 `<tag>` 与 `<tag attr="...">`；绝不因畸形 XML panic）。
fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    if xml.is_empty() || tag.is_empty() {
        return None;
    }
    let bytes = xml.as_bytes();
    let tag_bytes = tag.as_bytes();
    let open_prefix_len = 1 + tag_bytes.len();
    let close_pat = format!("</{tag}>");
    let close_bytes = close_pat.as_bytes();

    let mut pos = 0usize;
    while pos + open_prefix_len < bytes.len() {
        let Some(rel) = xml[pos..].find('<') else {
            break;
        };
        let start = pos + rel;
        let name_start = start + 1;
        let name_end = name_start + tag_bytes.len();
        if name_end <= bytes.len()
            && bytes[name_start..name_end].eq_ignore_ascii_case(tag_bytes)
            && let Some(&next_b) = bytes.get(name_end)
            && (next_b == b'>' || next_b.is_ascii_whitespace() || next_b == b'/')
        {
            // 定位起始标签闭合 `>`
            let gt_rel = xml[name_end..].find('>')?;
            let gt_idx = name_end + gt_rel;
            // 自闭合标签 `<tag ... />` 无文本体
            if gt_idx > start && bytes[gt_idx - 1] == b'/' {
                pos = gt_idx + 1;
                continue;
            }
            let content_start = gt_idx + 1;
            // 查找闭合标签 `</tag>`（大小写不敏感）
            let mut scan = content_start;
            while scan + close_bytes.len() <= bytes.len() {
                if bytes[scan..scan + close_bytes.len()].eq_ignore_ascii_case(close_bytes) {
                    let clean = unwrap_cdata_and_unescape(&xml[content_start..scan]);
                    return (!clean.is_empty()).then_some(clean);
                }
                scan += 1;
                while scan < bytes.len() && !xml.is_char_boundary(scan) {
                    scan += 1;
                }
            }
            return None;
        }
        pos = start + 1;
        while pos < bytes.len() && !xml.is_char_boundary(pos) {
            pos += 1;
        }
    }
    None
}

/// 从指定 XML 元素（如 `<img ...>`、`<voicemsg ...>`）提取属性值。
fn extract_xml_attr(xml: &str, elem: &str, attr: &str) -> Option<String> {
    if xml.is_empty() || elem.is_empty() || attr.is_empty() {
        return None;
    }
    let bytes = xml.as_bytes();
    let elem_bytes = elem.as_bytes();
    let attr_bytes = attr.as_bytes();
    let mut pos = 0usize;

    while pos + 1 + elem_bytes.len() < bytes.len() {
        let Some(rel) = xml[pos..].find('<') else {
            break;
        };
        let start = pos + rel;
        let name_start = start + 1;
        let name_end = name_start + elem_bytes.len();
        if name_end <= bytes.len()
            && bytes[name_start..name_end].eq_ignore_ascii_case(elem_bytes)
            && let Some(&next_b) = bytes.get(name_end)
            && (next_b == b'>' || next_b.is_ascii_whitespace() || next_b == b'/')
        {
            let tag_end = xml[name_end..]
                .find('>')
                .map(|r| name_end + r)
                .unwrap_or(bytes.len());
            let attrs_slice = &xml[name_end..tag_end];
            if let Some(val) = find_attr_value(attrs_slice, attr_bytes) {
                return Some(val);
            }
            pos = tag_end.saturating_add(1);
            continue;
        }
        pos = start + 1;
        while pos < bytes.len() && !xml.is_char_boundary(pos) {
            pos += 1;
        }
    }
    None
}

fn find_attr_value(attrs_slice: &str, attr_bytes: &[u8]) -> Option<String> {
    let bytes = attrs_slice.as_bytes();
    let mut i = 0usize;
    while i + attr_bytes.len() < bytes.len() {
        // 属性名前必须是边界（空白或起始）
        let prev_ok = i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'/';
        if prev_ok
            && i + attr_bytes.len() <= bytes.len()
            && bytes[i..i + attr_bytes.len()].eq_ignore_ascii_case(attr_bytes)
        {
            let mut j = i + attr_bytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let val_start = j + 1;
                    if let Some(end_rel) = attrs_slice[val_start..].find(quote as char) {
                        let clean =
                            unescape_xml_entities(&attrs_slice[val_start..val_start + end_rel])
                                .trim()
                                .to_string();
                        return (!clean.is_empty()).then_some(clean);
                    }
                    return None;
                }
            }
        }
        i += 1;
        while i < bytes.len() && !attrs_slice.is_char_boundary(i) {
            i += 1;
        }
    }
    None
}

/// 剥离 `<refermsg>...</refermsg>` 块，返回 `(去掉引用块的主 XML, 可选引用块内部 XML)`。
fn split_refermsg_block(xml: &str) -> (String, Option<String>) {
    let bytes = xml.as_bytes();
    let open_pat = b"<refermsg";
    let close_pat = b"</refermsg>";
    let mut pos = 0usize;
    while pos + open_pat.len() < bytes.len() {
        if bytes[pos..pos + open_pat.len()].eq_ignore_ascii_case(open_pat)
            && let Some(&b) = bytes.get(pos + open_pat.len())
            && (b == b'>' || b.is_ascii_whitespace())
            && let Some(gt_rel) = xml[pos + open_pat.len()..].find('>')
        {
            let inner_start = pos + open_pat.len() + gt_rel + 1;
            let mut scan = inner_start;
            while scan + close_pat.len() <= bytes.len() {
                if bytes[scan..scan + close_pat.len()].eq_ignore_ascii_case(close_pat) {
                    let close_end = scan + close_pat.len();
                    let refer_inner = xml[inner_start..scan].to_string();
                    let mut outer = String::with_capacity(xml.len());
                    outer.push_str(&xml[..pos]);
                    outer.push_str(&xml[close_end..]);
                    return (outer, Some(refer_inner));
                }
                scan += 1;
                while scan < bytes.len() && !xml.is_char_boundary(scan) {
                    scan += 1;
                }
            }
            // 有未闭合 `<refermsg>` 时截取到末尾防止主字段误匹配
            return (xml[..pos].to_string(), Some(xml[inner_start..].to_string()));
        }
        pos += 1;
        while pos < bytes.len() && !xml.is_char_boundary(pos) {
            pos += 1;
        }
    }
    (xml.to_string(), None)
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let single_line: String = input.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / KB)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{:.2} GB", bytes as f64 / GB)
    }
}

fn summarize_refer_content(raw_content: &str) -> String {
    let trimmed = raw_content.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('<') {
        if let Some(title) = extract_xml_tag(trimmed, "title") {
            return truncate_chars(&title, 60);
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("<img") {
            return "[图片]".to_string();
        }
        if lower.contains("<voicemsg") {
            return "[语音]".to_string();
        }
        if lower.contains("<videomsg") {
            return "[视频]".to_string();
        }
        if lower.contains("<location") {
            return "[位置]".to_string();
        }
        if lower.contains("<emoji") {
            return "[表情]".to_string();
        }
    }
    truncate_chars(trimmed, 60)
}

/// 从 XML `appmsg` 卡片提取 `<title>...</title>` 并做实体反转义。
pub fn extract_xml_title(xml: &str) -> Option<String> {
    let (outer, _) = split_refermsg_block(xml);
    extract_xml_tag(&outer, "title")
}

fn decode_appmsg_xml(xml: &str) -> (String, Vec<Segment>) {
    let (outer, refer_opt) = split_refermsg_block(xml);
    let subtype = extract_xml_tag(&outer, "type").and_then(|s| s.parse::<u32>().ok());
    let title = extract_xml_tag(&outer, "title");

    match subtype {
        Some(5) => {
            // 链接文章
            let mut text = match title.as_deref() {
                Some(t) => format!("[链接] {t}"),
                None => "[链接]".to_string(),
            };
            if let Some(des) = extract_xml_tag(&outer, "des") {
                let short_des = truncate_chars(&des, 80);
                if !short_des.is_empty() && title.as_deref() != Some(short_des.as_str()) {
                    text.push_str(&format!(" — {short_des}"));
                }
            }
            if let Some(url) = extract_xml_tag(&outer, "url") {
                let compact_url = truncate_chars(&url, 120);
                if !compact_url.is_empty() {
                    text.push_str(&format!(" ({compact_url})"));
                }
            }
            (text, Vec::new())
        }
        Some(6) => {
            // 文件
            let totallen = extract_xml_tag(&outer, "totallen").and_then(|s| s.parse::<u64>().ok());
            let text = match (title.as_deref(), totallen) {
                (Some(name), Some(sz)) => format!("[文件] {name} ({})", format_byte_size(sz)),
                (Some(name), None) => format!("[文件] {name}"),
                (None, Some(sz)) => format!("[文件] ({})", format_byte_size(sz)),
                (None, None) => "[文件]".to_string(),
            };
            let segments = match title {
                Some(name) => vec![Segment::File {
                    name,
                    size: totallen.unwrap_or(0),
                }],
                None => Vec::new(),
            };
            (text, segments)
        }
        Some(19) => {
            let text = match title {
                Some(t) => format!("[聊天记录] {t}"),
                None => "[聊天记录]".to_string(),
            };
            (text, Vec::new())
        }
        Some(33 | 36) => {
            let text = match title {
                Some(t) => format!("[小程序] {t}"),
                None => "[小程序]".to_string(),
            };
            (text, Vec::new())
        }
        Some(57) => {
            // 引用回复
            let (displayname, refer_summary) = match refer_opt.as_deref() {
                Some(refer) => (
                    extract_xml_tag(refer, "displayname"),
                    extract_xml_tag(refer, "content").map(|c| summarize_refer_content(&c)),
                ),
                None => (None, None),
            };
            let prefix = match (
                displayname.as_deref().filter(|s| !s.is_empty()),
                refer_summary.as_deref().filter(|s| !s.is_empty()),
            ) {
                (Some(name), Some(sum)) => format!("[回复 {name}: {sum}]"),
                (Some(name), None) => format!("[回复 {name}]"),
                (None, Some(sum)) => format!("[回复: {sum}]"),
                (None, None) => "[回复]".to_string(),
            };
            let text = match title {
                Some(t) => format!("{prefix} {t}"),
                None => prefix,
            };
            (text, Vec::new())
        }
        _ => {
            let text = match title {
                Some(t) => format!("[卡片] {t}"),
                None => "[应用消息]".to_string(),
            };
            (text, Vec::new())
        }
    }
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
        3 => {
            let md5 = extract_xml_attr(body_after_prefix, "img", "md5")
                .or_else(|| extract_xml_tag(body_after_prefix, "md5"))
                .unwrap_or_default();
            let text = if md5.is_empty() {
                "[图片]".to_string()
            } else {
                format!("[图片 md5={md5}]")
            };
            (
                text,
                vec![Segment::Image {
                    hash: md5,
                    url: None,
                }],
            )
        }
        34 => {
            let ms = extract_xml_attr(body_after_prefix, "voicemsg", "voicelength")
                .or_else(|| extract_xml_tag(body_after_prefix, "voicelength"))
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let text = if ms > 0 {
                let secs = (ms.saturating_add(500) / 1000).max(1);
                format!("[语音 {secs}s]")
            } else {
                "[语音]".to_string()
            };
            (text, Vec::new())
        }
        43 => {
            let secs = extract_xml_attr(body_after_prefix, "videomsg", "playlength")
                .or_else(|| extract_xml_tag(body_after_prefix, "playlength"))
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let text = if secs > 0 {
                format!("[视频 {secs}s]")
            } else {
                "[视频]".to_string()
            };
            (text, Vec::new())
        }
        47 => ("[表情]".to_string(), Vec::new()),
        48 => {
            let name = extract_xml_attr(body_after_prefix, "location", "poiname")
                .or_else(|| extract_xml_attr(body_after_prefix, "location", "label"))
                .or_else(|| extract_xml_tag(body_after_prefix, "poiname"))
                .or_else(|| extract_xml_tag(body_after_prefix, "label"));
            let text = match name {
                Some(loc) => format!("[位置] {loc}"),
                None => "[位置]".to_string(),
            };
            (text, Vec::new())
        }
        49 => decode_appmsg_xml(body_after_prefix),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_row(local_type: i64, content: &[u8]) -> RawMsgRow {
        RawMsgRow {
            local_id: 100,
            server_id: Some(100),
            create_time: 1_700_000_000,
            local_type,
            message_content: content.to_vec(),
            compress_content: Vec::new(),
            packed_info: Vec::new(),
            real_sender_id: None,
        }
    }

    fn zstd_raw(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x00];
        let hdr = 1u32 | ((payload.len() as u32) << 3);
        out.push((hdr & 0xff) as u8);
        out.push(((hdr >> 8) & 0xff) as u8);
        out.push(((hdr >> 16) & 0xff) as u8);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn type_1_plain_text_and_group_prefix_zstd() {
        let mut row = raw_row(1, b"");
        row.compress_content = zstd_raw("wxid_sender1:\n今天下午三点开会".as_bytes());
        let decoded = decode_raw_row(
            &row,
            "999@chatroom",
            &ContactBook::default(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(decoded.scope, "group");
        assert_eq!(decoded.sender_id, "wxid_sender1");
        assert_eq!(decoded.text, "今天下午三点开会");
        assert_eq!(decoded.ts_ms, 1_700_000_000_000);
        assert_eq!(
            decoded.segments,
            vec![Segment::Text {
                text: "今天下午三点开会".into()
            }]
        );
    }

    #[test]
    fn type_3_image_extracts_optional_md5_clue() {
        let row_with_md5 = raw_row(
            3,
            br#"<msg><img aeskey="abc" md5="d41d8cd98f00b204e9800998ecf8427e" length="1234" /></msg>"#,
        );
        let d1 = decode_raw_row(
            &row_with_md5,
            "wxid_bob",
            &ContactBook::default(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(d1.text, "[图片 md5=d41d8cd98f00b204e9800998ecf8427e]");
        assert_eq!(
            d1.segments,
            vec![Segment::Image {
                hash: "d41d8cd98f00b204e9800998ecf8427e".into(),
                url: None,
            }]
        );

        let row_plain = raw_row(3, b"<msg><img /></msg>");
        let d2 = decode_raw_row(
            &row_plain,
            "wxid_bob",
            &ContactBook::default(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(d2.text, "[图片]");
        assert_eq!(
            d2.segments,
            vec![Segment::Image {
                hash: String::new(),
                url: None,
            }]
        );
    }

    #[test]
    fn type_34_voice_extracts_voicelength_ms() {
        let row = raw_row(
            34,
            br#"<msg><voicemsg voicelength="6400" format="4" /></msg>"#,
        );
        let d = decode_raw_row(&row, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(d.text, "[语音 6s]");

        let row_empty = raw_row(34, b"<msg><voicemsg /></msg>");
        let d2 = decode_raw_row(
            &row_empty,
            "wxid_a",
            &ContactBook::default(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(d2.text, "[语音]");

        let row_max = raw_row(
            34,
            br#"<msg><voicemsg voicelength="18446744073709551615" /></msg>"#,
        );
        let d_max =
            decode_raw_row(&row_max, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(d_max.text, "[语音 18446744073709551s]");
    }

    #[test]
    fn type_43_video_extracts_playlength_sec() {
        let row = raw_row(43, br#"<msg><videomsg playlength="18" /></msg>"#);
        let d = decode_raw_row(&row, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(d.text, "[视频 18s]");

        let row_empty = raw_row(43, b"<msg><videomsg /></msg>");
        let d2 = decode_raw_row(
            &row_empty,
            "wxid_a",
            &ContactBook::default(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(d2.text, "[视频]");
    }

    #[test]
    fn type_47_emoji_and_type_48_location() {
        let emoji = raw_row(47, b"<msg><emoji /></msg>");
        let de =
            decode_raw_row(&emoji, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(de.text, "[表情]");

        let loc = raw_row(
            48,
            "<msg><location x=\"31.2\" y=\"121.4\" label=\"上海市静安区\" poiname=\"静安寺 &amp; 广场\" /></msg>"
                .as_bytes(),
        );
        let dl = decode_raw_row(&loc, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(dl.text, "[位置] 静安寺 & 广场");

        let loc_label_only = raw_row(
            48,
            "<msg><location label=\"中山公园\" poiname=\"\" /></msg>".as_bytes(),
        );
        let dl2 = decode_raw_row(
            &loc_label_only,
            "wxid_a",
            &ContactBook::default(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(dl2.text, "[位置] 中山公园");
    }

    #[test]
    fn type_49_link_article_subtype_5() {
        let xml = "<msg><appmsg><title><![CDATA[Rust 异步指南 & 实践]]></title><des>深入浅出讲清楚 &amp; Tokio</des><type>5</type><url>https://example.org/post?id=1</url></appmsg></msg>";
        let row = raw_row(49, xml.as_bytes());
        let d = decode_raw_row(&row, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(
            d.text,
            "[链接] Rust 异步指南 & 实践 — 深入浅出讲清楚 & Tokio (https://example.org/post?id=1)"
        );
    }

    #[test]
    fn type_49_file_subtype_6_formats_human_size_and_segment() {
        let xml = "<msg><appmsg><title>架构设计_v2.pdf</title><type>6</type><appattach><totallen>1572864</totallen></appattach></appmsg></msg>";
        let row = raw_row(49, xml.as_bytes());
        let d = decode_raw_row(&row, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(d.text, "[文件] 架构设计_v2.pdf (1.5 MB)");
        assert_eq!(
            d.segments,
            vec![Segment::File {
                name: "架构设计_v2.pdf".into(),
                size: 1_572_864,
            }]
        );
    }

    #[test]
    fn type_49_forward_and_miniprogram_subtypes() {
        let fwd = raw_row(
            49,
            "<msg><appmsg><title>周例会的聊天记录</title><type>19</type></appmsg></msg>".as_bytes(),
        );
        let df = decode_raw_row(&fwd, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(df.text, "[聊天记录] 周例会的聊天记录");

        let mp33 = raw_row(
            49,
            "<msg><appmsg><title>共享文档协作</title><type>33</type></appmsg></msg>".as_bytes(),
        );
        let dm1 =
            decode_raw_row(&mp33, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(dm1.text, "[小程序] 共享文档协作");

        let mp36 = raw_row(
            49,
            "<msg><appmsg><title>会议签到</title><type>36</type></appmsg></msg>".as_bytes(),
        );
        let dm2 =
            decode_raw_row(&mp36, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert_eq!(dm2.text, "[小程序] 会议签到");
    }

    #[test]
    fn type_49_quote_reply_subtype_57_handles_entities_and_truncation() {
        let xml = "wxid_replier:\n<msg><appmsg><title>收到，马上处理 &lt;OK&gt;</title><type>57</type><refermsg><displayname>张工</displayname><content>请核对接口 &amp; 状态码，并确认今晚十点前能否完成全部联调测试、回归用例验证以及发布上线前检查清单的所有条目与灰度观察配置以及回滚预案</content></refermsg></appmsg></msg>";
        let row = raw_row(49, xml.as_bytes());
        let d = decode_raw_row(
            &row,
            "100@chatroom",
            &ContactBook::default(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(d.sender_id, "wxid_replier");
        assert!(d.text.starts_with("[回复 张工: 请核对接口 & 状态码"));
        assert!(d.text.contains("…] 收到，马上处理 <OK>"));
    }

    #[test]
    fn type_49_other_and_type_10000_and_malformed_xml() {
        let sys = raw_row(10000, b"\"Alice\" invited you");
        assert!(
            decode_raw_row(
                &sys,
                "100@chatroom",
                &ContactBook::default(),
                &HashMap::new()
            )
            .is_none()
        );

        let generic_card = raw_row(
            49,
            "<msg><appmsg><title>通知中心</title><type>2001</type></appmsg></msg>".as_bytes(),
        );
        let dg = decode_raw_row(
            &generic_card,
            "wxid_a",
            &ContactBook::default(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(dg.text, "[卡片] 通知中心");

        let no_title = raw_row(49, b"<msg><appmsg><type>99</type></appmsg></msg>");
        let dn = decode_raw_row(
            &no_title,
            "wxid_a",
            &ContactBook::default(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(dn.text, "[应用消息]");

        // 畸形/截断 XML 与包含非 ASCII 的多字节切分绝不 panic
        let broken = raw_row(
            49,
            b"<msg><appmsg><type>57</type><title><![CDATA[\xE4\xB8\xAD\xE6\x96\x87\xE6\x88\xAA\xE6\x96\xAD<refermsg><displayname>Alice</displayname><content>broken",
        );
        let db =
            decode_raw_row(&broken, "wxid_a", &ContactBook::default(), &HashMap::new()).unwrap();
        assert!(!db.text.is_empty());
    }
}
