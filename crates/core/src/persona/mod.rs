//! 角色卡：系统提示词、开场对话、工具白名单与作用域绑定。
//!
//! 字段与语义对齐 AstrBot Persona（AGPL-3.0），此处为独立实现，未拷贝其代码。

pub mod render;
pub mod select;
pub mod store;

use serde::{Deserialize, Serialize};

/// 内置角色 id，初始化时若缺失则写入，不允许删除。
pub const DEFAULT_PERSONA_ID: &str = "default";
/// 与 AstrBot DEFAULT_PERSONALITY.prompt 一致。
pub const DEFAULT_SYSTEM_PROMPT: &str = "You are a helpful and friendly assistant.";

/// 绑定作用域，优先级 global < platform < account < conversation。
pub const SCOPES: [&str; 4] = ["global", "platform", "account", "conversation"];

pub fn is_valid_scope(s: &str) -> bool {
    SCOPES.contains(&s)
}

/// 一条开场对话。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dialog {
    pub role: String,
    pub content: String,
}

/// 数据库行。
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Persona {
    pub persona_id: String,
    pub name: String,
    pub system_prompt: String,
    pub begin_dialogs: String,
    pub tools: Option<String>,
    pub skills: Option<String>,
    pub custom_error_message: Option<String>,
    pub folder_id: Option<String>,
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 对外视图：把 JSON 文本字段解码成结构，前端不必再 parse。
#[derive(Debug, Clone, Serialize)]
pub struct PersonaView {
    pub persona_id: String,
    pub name: String,
    pub system_prompt: String,
    pub begin_dialogs: Vec<Dialog>,
    pub tools: Option<Vec<String>>,
    pub skills: Option<Vec<String>>,
    pub custom_error_message: Option<String>,
    pub folder_id: Option<String>,
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<Persona> for PersonaView {
    fn from(p: Persona) -> Self {
        Self {
            persona_id: p.persona_id,
            name: p.name,
            system_prompt: p.system_prompt,
            begin_dialogs: serde_json::from_str(&p.begin_dialogs).unwrap_or_default(),
            tools: p.tools.and_then(|s| serde_json::from_str(&s).ok()),
            skills: p.skills.and_then(|s| serde_json::from_str(&s).ok()),
            custom_error_message: p.custom_error_message,
            folder_id: p.folder_id,
            sort_order: p.sort_order,
            created_at: p.created_at,
            updated_at: p.updated_at,
        }
    }
}

/// 新建/更新入参。tools 三态：缺省=全部工具，[]=禁用，列表=白名单。
#[derive(Debug, Clone, Deserialize)]
pub struct PersonaInput {
    pub persona_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub system_prompt: String,
    #[serde(default)]
    pub begin_dialogs: Vec<Dialog>,
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    #[serde(default)]
    pub custom_error_message: Option<String>,
    #[serde(default)]
    pub folder_id: Option<String>,
    #[serde(default)]
    pub sort_order: Option<i64>,
}

pub fn validate(input: &PersonaInput) -> Result<(), String> {
    if input.system_prompt.trim().is_empty() {
        return Err("system_prompt 不能为空".into());
    }
    if input.begin_dialogs.len() % 2 != 0 {
        return Err("begin_dialogs 必须是偶数条（user/assistant 成对）".into());
    }
    for (i, d) in input.begin_dialogs.iter().enumerate() {
        let expect = if i % 2 == 0 { "user" } else { "assistant" };
        if d.role != expect {
            return Err(format!("begin_dialogs 第 {} 条 role 应为 {expect}", i + 1));
        }
        if d.content.trim().is_empty() {
            return Err(format!("begin_dialogs 第 {} 条内容为空", i + 1));
        }
    }
    for (label, list) in [("tools", &input.tools), ("skills", &input.skills)] {
        if let Some(items) = list {
            if items.iter().any(|s| s.trim().is_empty()) {
                return Err(format!("{label} 里不能有空名称"));
            }
        }
    }
    Ok(())
}
