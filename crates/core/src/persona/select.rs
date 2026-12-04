//! 按作用域优先级选角色卡：conversation > account > platform > global > default。
use super::{store, PersonaView};
use crate::persona::DEFAULT_PERSONA_ID;
use sqlx::SqlitePool;

/// 由具体到宽泛的候选绑定，命中即用。
pub fn candidates(
    platform: &str,
    account: &str,
    conversation: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("conversation", conversation.to_string()),
        ("account", account.to_string()),
        ("platform", platform.to_string()),
        ("global", "*".to_string()),
    ]
}

pub async fn resolve(
    pool: &SqlitePool,
    platform: &str,
    account: &str,
    conversation: &str,
) -> anyhow::Result<PersonaView> {
    for (scope, target) in candidates(platform, account, conversation) {
        if target.is_empty() {
            continue;
        }
        if let Some(pid) = store::binding_persona(pool, scope, &target).await? {
            if let Some(p) = store::get(pool, &pid).await? {
                return Ok(p.into());
            }
        }
    }
    store::get(pool, DEFAULT_PERSONA_ID)
        .await?
        .map(Into::into)
        .ok_or_else(|| anyhow::anyhow!("default 角色卡缺失"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_order_is_specific_first() {
        let c = candidates("qq", "1000", "qq:1000:private:42");
        let scopes: Vec<_> = c.iter().map(|(s, _)| *s).collect();
        assert_eq!(
            scopes,
            vec!["conversation", "account", "platform", "global"]
        );
        assert_eq!(c[3].1, "*");
    }
}
