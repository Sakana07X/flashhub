//! 手动密钥输入解析（64hex enc_key / 96hex key+salt / x'<96hex>' / JSON 映射 / passphrase）。

use std::collections::HashMap;

use super::{KeyCandidate, KeySource};

fn decode_hex_32(s: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(s.trim()).ok()?;
    bytes.try_into().ok()
}

fn decode_hex_48(s: &str) -> Option<([u8; 32], [u8; 16])> {
    let bytes = hex::decode(s.trim()).ok()?;
    if bytes.len() != 48 {
        return None;
    }
    let mut enc_key = [0u8; 32];
    let mut salt = [0u8; 16];
    enc_key.copy_from_slice(&bytes[..32]);
    salt.copy_from_slice(&bytes[32..48]);
    Some((enc_key, salt))
}

/// 尝试解析 `x'<96hex>'` 或 `X'<96hex>'` 或纯 96hex / 64hex 字符串。
pub fn parse_key_literal(raw: &str) -> Option<KeyCandidate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // x'<96hex>' 或 x'<64hex>'（零切片 panic）
    if let Some(rest) = trimmed
        .strip_prefix("x'")
        .or_else(|| trimmed.strip_prefix("X'"))
        && let Some(inner) = rest.strip_suffix('\'')
    {
        if inner.len() == 96
            && let Some((enc_key, salt)) = decode_hex_48(inner)
        {
            return Some(KeyCandidate::EncKeyWithSalt {
                enc_key,
                salt,
                source: KeySource::Manual,
            });
        }
        if inner.len() == 64
            && let Some(enc_key) = decode_hex_32(inner)
        {
            return Some(KeyCandidate::RawEncKey {
                enc_key,
                source: KeySource::Manual,
            });
        }
    }

    // 96 位十六进制（允许带 0x 前缀）
    let hex_str = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex_str.len() == 96
        && hex_str.bytes().all(|b| b.is_ascii_hexdigit())
        && let Some((enc_key, salt)) = decode_hex_48(hex_str)
    {
        return Some(KeyCandidate::EncKeyWithSalt {
            enc_key,
            salt,
            source: KeySource::Manual,
        });
    }

    // 64 位十六进制 enc_key
    if hex_str.len() == 64
        && hex_str.bytes().all(|b| b.is_ascii_hexdigit())
        && let Some(enc_key) = decode_hex_32(hex_str)
    {
        return Some(KeyCandidate::RawEncKey {
            enc_key,
            source: KeySource::Manual,
        });
    }

    None
}

/// 解析用户手动输入的密钥文本，返回有序的候选列表（供首页 HMAC 验真）。
pub fn parse_manual_key_input(raw: &str) -> anyhow::Result<Vec<KeyCandidate>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("手动密钥输入不能为空");
    }

    // 1. JSON 映射：{"message_0.db": "<64hex>", ...} 或多条目数组
    if trimmed.starts_with('{') {
        let map: HashMap<String, String> = serde_json::from_str(trimmed)
            .map_err(|e| anyhow::anyhow!("解析 JSON 密钥映射失败: {e}"))?;
        let mut entries = HashMap::new();
        let mut extra = Vec::new();
        for (db_name, val) in map {
            let clean_val = val.trim();
            if let Some(lit) = parse_key_literal(clean_val) {
                match lit {
                    KeyCandidate::RawEncKey { enc_key, .. } => {
                        entries.insert(db_name.trim().replace('\\', "/"), enc_key);
                    }
                    KeyCandidate::EncKeyWithSalt { enc_key, salt, .. } => {
                        entries.insert(db_name.trim().replace('\\', "/"), enc_key);
                        extra.push(KeyCandidate::EncKeyWithSalt {
                            enc_key,
                            salt,
                            source: KeySource::Manual,
                        });
                    }
                    other => extra.push(other),
                }
            } else {
                anyhow::bail!("JSON 映射中 `{db_name}` 的密钥格式无效（需要 64/96 位十六进制）");
            }
        }
        let mut out = Vec::new();
        if !entries.is_empty() {
            out.push(KeyCandidate::PerDbMap {
                entries,
                source: KeySource::Manual,
            });
        }
        out.extend(extra);
        if out.is_empty() {
            anyhow::bail!("JSON 密钥映射为空");
        }
        return Ok(out);
    }

    // 2. 支持多行/逗号分隔的 x'<96hex>' 或 96hex/64hex
    if trimmed.contains('\n') || trimmed.contains(';') {
        let mut out = Vec::new();
        for part in trimmed.split(['\n', ';']) {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            if let Some(c) = parse_key_literal(p) {
                out.push(c);
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }

    // 3. 单条字面量
    if let Some(cand) = parse_key_literal(trimmed) {
        let mut out = vec![cand.clone()];
        // 兼容把 64 位 hex 既当 raw enc_key 也尝试当 32 字节 raw passphrase
        if let KeyCandidate::RawEncKey { enc_key, .. } = cand {
            out.push(KeyCandidate::Passphrase {
                bytes: enc_key.to_vec(),
                source: KeySource::Manual,
            });
        }
        return Ok(out);
    }

    // 4. 普通 passphrase 文本（PBKDF2 256,000 轮）
    Ok(vec![KeyCandidate::Passphrase {
        bytes: trimmed.as_bytes().to_vec(),
        source: KeySource::Manual,
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_xquote_json_and_passphrase() {
        let hex64 = "11".repeat(32);
        let c1 = parse_manual_key_input(&hex64).unwrap();
        assert!(matches!(c1[0], KeyCandidate::RawEncKey { .. }));

        let hex96 = format!("{}{}", "22".repeat(32), "33".repeat(16));
        let c2 = parse_manual_key_input(&format!("x'{hex96}'")).unwrap();
        assert!(matches!(c2[0], KeyCandidate::EncKeyWithSalt { .. }));

        let json_in = format!(r#"{{"message_0.db":"{hex64}","contact/contact.db":"{hex64}"}}"#);
        let c3 = parse_manual_key_input(&json_in).unwrap();
        assert!(matches!(c3[0], KeyCandidate::PerDbMap { .. }));

        let c4 = parse_manual_key_input("my-passphrase").unwrap();
        assert!(matches!(c4[0], KeyCandidate::Passphrase { .. }));

        // 边界畸形字面量绝不发生切片 panic
        for edge in ["x'", "X'", "x''", "X''"] {
            assert!(parse_key_literal(edge).is_none());
        }
        assert!(parse_manual_key_input(r#"{"message_0.db":"x'"}"#).is_err());
        assert!(parse_manual_key_input(r#"{"message_0.db":"X'"}"#).is_err());
        assert!(parse_manual_key_input(r#"{"message_0.db":"x''"}"#).is_err());
        assert!(matches!(
            parse_manual_key_input("x'").unwrap()[0],
            KeyCandidate::Passphrase { .. }
        ));
        assert!(matches!(
            parse_manual_key_input("X'").unwrap()[0],
            KeyCandidate::Passphrase { .. }
        ));
        assert!(matches!(
            parse_manual_key_input("x''").unwrap()[0],
            KeyCandidate::Passphrase { .. }
        ));
    }
}
