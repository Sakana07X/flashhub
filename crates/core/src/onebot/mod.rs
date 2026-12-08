pub mod api;
pub mod event;
pub mod ws_sink;

use serde::{Deserialize, Serialize};

/// OneBot v11 实例的收发工作模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountMode {
    ReceiveOnly,   // 只收不发 · 严格只读
    Bidirectional, // 可收可发
    SendOnly,      // 只发不收
}

impl AccountMode {
    /// 解析模式字符串，向后兼容历史 `readonly` 与 `interactive` 别名。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "receive_only" | "readonly" => Some(Self::ReceiveOnly),
            "bidirectional" | "interactive" => Some(Self::Bidirectional),
            "send_only" => Some(Self::SendOnly),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReceiveOnly => "receive_only",
            Self::Bidirectional => "bidirectional",
            Self::SendOnly => "send_only",
        }
    }

    /// 是否允许将收到的普通消息事件入库。
    pub fn can_ingest(&self) -> bool {
        matches!(self, Self::ReceiveOnly | Self::Bidirectional)
    }

    /// 是否允许通过该实例主动发送消息或回复。
    pub fn can_send(&self) -> bool {
        matches!(self, Self::Bidirectional | Self::SendOnly)
    }
}

#[cfg(test)]
mod tests {
    use super::AccountMode;

    #[test]
    fn account_mode_parse_and_permissions() {
        assert_eq!(
            AccountMode::parse("receive_only"),
            Some(AccountMode::ReceiveOnly)
        );
        assert_eq!(
            AccountMode::parse("readonly"),
            Some(AccountMode::ReceiveOnly)
        );
        assert_eq!(
            AccountMode::parse("READONLY"),
            Some(AccountMode::ReceiveOnly)
        );
        assert_eq!(
            AccountMode::parse("bidirectional"),
            Some(AccountMode::Bidirectional)
        );
        assert_eq!(
            AccountMode::parse("interactive"),
            Some(AccountMode::Bidirectional)
        );
        assert_eq!(AccountMode::parse("send_only"), Some(AccountMode::SendOnly));
        assert_eq!(AccountMode::parse("unknown"), None);

        assert!(AccountMode::ReceiveOnly.can_ingest());
        assert!(!AccountMode::ReceiveOnly.can_send());
        assert_eq!(AccountMode::ReceiveOnly.as_str(), "receive_only");

        assert!(AccountMode::Bidirectional.can_ingest());
        assert!(AccountMode::Bidirectional.can_send());
        assert_eq!(AccountMode::Bidirectional.as_str(), "bidirectional");

        assert!(!AccountMode::SendOnly.can_ingest());
        assert!(AccountMode::SendOnly.can_send());
        assert_eq!(AccountMode::SendOnly.as_str(), "send_only");
    }
}
