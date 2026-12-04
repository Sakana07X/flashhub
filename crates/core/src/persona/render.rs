//! 把角色卡、历史与当前消息装配成对话轮次。
use super::PersonaView;
use crate::llm::client::ChatTurn;

/// system → begin_dialogs → 历史 → 当前用户消息。
pub fn assemble(persona: &PersonaView, history: &[ChatTurn], user_text: &str) -> Vec<ChatTurn> {
    let mut turns = Vec::with_capacity(history.len() + persona.begin_dialogs.len() + 2);
    turns.push(ChatTurn::system(persona.system_prompt.clone()));
    for d in &persona.begin_dialogs {
        turns.push(ChatTurn {
            role: d.role.clone(),
            content: d.content.clone(),
        });
    }
    turns.extend(history.iter().cloned());
    turns.push(ChatTurn::user(user_text.to_string()));
    turns
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persona::Dialog;

    fn persona() -> PersonaView {
        PersonaView {
            persona_id: "default".into(),
            name: "默认".into(),
            system_prompt: "你是助手".into(),
            begin_dialogs: vec![
                Dialog {
                    role: "user".into(),
                    content: "你好".into(),
                },
                Dialog {
                    role: "assistant".into(),
                    content: "你好呀".into(),
                },
            ],
            tools: None,
            skills: None,
            custom_error_message: None,
            folder_id: None,
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn orders_system_dialogs_history_then_user() {
        let h = vec![ChatTurn::user("上一句"), ChatTurn::assistant("上一答")];
        let t = assemble(&persona(), &h, "现在的问题");
        let roles: Vec<_> = t.iter().map(|x| x.role.as_str()).collect();
        assert_eq!(
            roles,
            vec!["system", "user", "assistant", "user", "assistant", "user"]
        );
        assert_eq!(t.last().unwrap().content, "现在的问题");
        assert!(t[0].content.contains("助手"));
    }
}
