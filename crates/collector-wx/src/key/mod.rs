//! 微信 4.2.x 密钥获取与验真模块（进程只读内存扫描 / PE 静态常量 / 手动降级 + 首页 HMAC 验真）。

pub mod manual;
pub mod mem_scan;
pub mod verify;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// 密钥来源标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    #[default]
    None,
    Memory,
    PeStatic,
    Manual,
}

impl KeySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Memory => "memory",
            Self::PeStatic => "pe_static",
            Self::Manual => "manual",
        }
    }
}

/// 待验真的密钥候选。
#[derive(Clone)]
pub enum KeyCandidate {
    /// 32 字节 `enc_key` + 16 字节 `salt`（来自 `x'<96hex>'` 锚点或手动输入）。
    EncKeyWithSalt {
        enc_key: [u8; 32],
        salt: [u8; 16],
        source: KeySource,
    },
    /// 仅 32 字节 `enc_key`（可用于任意库尝试，也兼容当做 32B passphrase）。
    RawEncKey {
        enc_key: [u8; 32],
        source: KeySource,
    },
    /// 账号级口令（经 PBKDF2-HMAC-SHA512 256,000 轮按每库 salt 派生 `enc_key`）。
    Passphrase { bytes: Vec<u8>, source: KeySource },
    /// 按库名 / 相对路径指定的 `enc_key` 映射（如 JSON 导入）。
    PerDbMap {
        entries: HashMap<String, [u8; 32]>,
        source: KeySource,
    },
}

impl KeyCandidate {
    pub fn source(&self) -> KeySource {
        match self {
            Self::EncKeyWithSalt { source, .. }
            | Self::RawEncKey { source, .. }
            | Self::Passphrase { source, .. }
            | Self::PerDbMap { source, .. } => *source,
        }
    }
}

impl std::fmt::Debug for KeyCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EncKeyWithSalt { salt, source, .. } => f
                .debug_struct("EncKeyWithSalt")
                .field("salt", &hex::encode(salt))
                .field("source", source)
                .finish(),
            Self::RawEncKey { source, .. } => {
                f.debug_struct("RawEncKey").field("source", source).finish()
            }
            Self::Passphrase { bytes, source } => f
                .debug_struct("Passphrase")
                .field("len", &bytes.len())
                .field("source", source)
                .finish(),
            Self::PerDbMap { entries, source } => f
                .debug_struct("PerDbMap")
                .field("count", &entries.len())
                .field("source", source)
                .finish(),
        }
    }
}
