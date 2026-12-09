//! 类 AstrBot 通用机器人触发路由与内置指令引擎。

use crate::VERSION;
use crate::config::QaConfig;
use crate::llm::client::LlmClient;
use crate::onebot::AccountMode;
use crate::onebot::event::{Event, MessageEvent};
use crate::onebot::ws_sink::{OneBotRegistry, Sender, WsSink};
use crate::persona;
use crate::qa::{self, QaMessage, ReplyTarget};
use crate::runtime::BotPolicy;
use regex::Regex;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const COLLECTOR_ONLINE_WINDOW_MS: i64 = 90_000;

/// 机器人触发判定上下文。
#[derive(Debug, Clone)]
pub struct BotRouteContext<'a> {
    pub instance_id: &'a str,
    pub mode: AccountMode,
    pub instance_bot_enabled: bool,
    pub owner_qq: &'a str,
    pub policy: &'a BotPolicy,
}

/// 内置指令枚举。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuiltinCommand {
    Help,
    Ping,
    Reset,
    Status,
    Important { limit: usize },
    Search { query: String },
    Sources,
    Persona { selector: Option<String> },
}

/// 路由命中后的动作。
#[derive(Debug, Clone)]
pub enum BotAction {
    /// 直接回复固定提示文本。
    Reply { target: ReplyTarget, text: String },
    /// 执行内置指令。
    Builtin {
        instance_id: String,
        mode: AccountMode,
        conv_key: String,
        platform: String,
        account: String,
        target: ReplyTarget,
        command: BuiltinCommand,
        is_owner: bool,
    },
    /// 交由 LLM 问答引擎处理。
    LlmQa(QaMessage),
}

fn cq_at_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[CQ:at,qq=([^\],\s]+)(?:,[^\]]*)?\]").ok())
        .as_ref()
}

fn strip_cq_at_self(input: &str, self_id: &str) -> (String, bool) {
    if self_id.is_empty() || self_id == "0" {
        return (input.to_string(), false);
    }
    let Some(re) = cq_at_regex() else {
        return (input.to_string(), false);
    };
    let mut mentioned = false;
    let mut out = String::with_capacity(input.len());
    let mut last = 0;
    for caps in re.captures_iter(input) {
        let Some(full) = caps.get(0) else {
            continue;
        };
        let qq = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        out.push_str(&input[last..full.start()]);
        if qq == self_id {
            mentioned = true;
        } else {
            out.push_str(full.as_str());
        }
        last = full.end();
    }
    out.push_str(&input[last..]);
    (out, mentioned)
}

fn segment_at_qq(seg: &Value) -> Option<String> {
    if seg.get("type").and_then(Value::as_str) != Some("at") {
        return None;
    }
    match seg.get("data").and_then(|d| d.get("qq")) {
        Some(Value::String(s)) => Some(s.trim().to_string()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn strip_leading_plain_at(text: &str, self_id: &str) -> (String, bool) {
    if self_id.is_empty() || self_id == "0" {
        return (text.trim().to_string(), false);
    }
    let mut cur = text.trim_start();
    let mut mentioned = false;
    let needle = format!("@{self_id}");
    while let Some(rest) = cur.strip_prefix(&needle) {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            mentioned = true;
            cur = rest.trim_start();
        } else {
            break;
        }
    }
    (cur.trim().to_string(), mentioned)
}

/// 提取纯文本内容并检测是否 `@机器人`（兼容标准 OneBot v11 `at` 段与 CQ 码），剥离前导 `@机器人`。
pub fn extract_text_and_at(m: &MessageEvent) -> (String, bool) {
    let self_id = m.self_id.to_string();
    let has_self_id = m.self_id > 0;
    let mut mentioned_self = false;
    let mut text = String::new();

    match &m.message {
        Value::Array(segs) => {
            for seg in segs {
                let ty = seg.get("type").and_then(Value::as_str).unwrap_or("");
                match ty {
                    "at" => {
                        if let Some(qq) = segment_at_qq(seg) {
                            if has_self_id && qq == self_id {
                                mentioned_self = true;
                            } else {
                                if !text.is_empty() && !text.ends_with(char::is_whitespace) {
                                    text.push(' ');
                                }
                                text.push('@');
                                text.push_str(&qq);
                            }
                        }
                    }
                    "text" => {
                        if let Some(raw) = seg
                            .get("data")
                            .and_then(|d| d.get("text"))
                            .and_then(Value::as_str)
                        {
                            let (cleaned, cq_hit) = strip_cq_at_self(raw, &self_id);
                            if cq_hit {
                                mentioned_self = true;
                            }
                            text.push_str(&cleaned);
                        }
                    }
                    _ => {}
                }
            }
        }
        Value::String(s) if !s.trim().is_empty() => {
            let (cleaned, cq_hit) = strip_cq_at_self(s, &self_id);
            if cq_hit {
                mentioned_self = true;
            }
            text.push_str(&cleaned);
        }
        _ => {}
    }

    if text.trim().is_empty() && !m.raw_message.trim().is_empty() {
        let (cleaned, cq_hit) = strip_cq_at_self(&m.raw_message, &self_id);
        if cq_hit {
            mentioned_self = true;
        }
        text = cleaned;
    }

    let (stripped, plain_hit) = strip_leading_plain_at(&text, &self_id);
    if plain_hit {
        mentioned_self = true;
    }
    (stripped, mentioned_self)
}

/// 按严格门禁顺序判定 OneBot v11 事件是否触发机器人动作。
pub fn route(ev: &Event, ctx: &BotRouteContext<'_>) -> Option<BotAction> {
    // 1. 实例模式与全局/实例开关硬门禁
    if !ctx.mode.can_send() || !ctx.instance_bot_enabled || !ctx.policy.enabled {
        return None;
    }

    // 2. 必须为消息事件，且忽略机器人自身回环消息
    let Event::Message(m) = ev else {
        return None;
    };
    if m.user_id == m.self_id {
        return None;
    }

    // 3. 场景开关门禁
    if m.is_group() {
        let group_allowed = match ctx.mode {
            AccountMode::SendOnly => ctx.policy.send_only_allow_group,
            AccountMode::Bidirectional => ctx.policy.allow_group,
            AccountMode::ReceiveOnly => false,
        };
        if !group_allowed {
            return None;
        }
    } else if !ctx.policy.allow_private {
        return None;
    }

    // 4. @机器人 与指令前缀解析
    let (text, mentioned_self) = extract_text_and_at(m);
    if text.is_empty() {
        return None;
    }
    let prefix = ctx.policy.command_prefix.as_str();
    let has_prefix = !prefix.is_empty() && text.starts_with(prefix);
    if m.is_group() && ctx.policy.group_require_at_or_prefix && !mentioned_self && !has_prefix {
        return None;
    }

    // 5. 身份与权限门禁
    let owner = ctx.owner_qq.trim();
    let is_owner = !owner.is_empty() && m.user_id.to_string() == owner;
    if ctx.policy.owner_only && !is_owner {
        return None;
    }

    // 6. 指令与问答分流
    let platform = "qq".to_string();
    let account = if m.self_id > 0 {
        m.self_id.to_string()
    } else {
        ctx.instance_id.to_string()
    };
    let (scope, key, target) = if m.is_group() {
        let gid = m.group_id?;
        (
            "group",
            gid.to_string(),
            ReplyTarget::Group(gid.to_string()),
        )
    } else {
        (
            "private",
            m.user_id.to_string(),
            ReplyTarget::Private(m.user_id.to_string()),
        )
    };
    let conv_key = format!("{platform}:{account}:{scope}:{key}");

    if ctx.policy.builtin_commands
        && !prefix.is_empty()
        && let Some(after_prefix) = text.strip_prefix(prefix)
    {
        let trimmed = after_prefix.trim_start();
        if trimmed.is_empty() {
            return None;
        }
        let (cmd_raw, arg_raw) = match trimmed.find(char::is_whitespace) {
            Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
            None => (trimmed, ""),
        };
        let cmd = cmd_raw.to_ascii_lowercase();
        let make_builtin = |command: BuiltinCommand| BotAction::Builtin {
            instance_id: ctx.instance_id.to_string(),
            mode: ctx.mode,
            conv_key: conv_key.clone(),
            platform: platform.clone(),
            account: account.clone(),
            target: target.clone(),
            command,
            is_owner,
        };
        let owner_deny = || BotAction::Reply {
            target: target.clone(),
            text: "该指令仅限管理员使用".to_string(),
        };

        match cmd.as_str() {
            "help" => return Some(make_builtin(BuiltinCommand::Help)),
            "ping" => return Some(make_builtin(BuiltinCommand::Ping)),
            "reset" => {
                if m.is_group() && !is_owner {
                    return Some(owner_deny());
                }
                return Some(make_builtin(BuiltinCommand::Reset));
            }
            "status" => {
                return Some(if is_owner {
                    make_builtin(BuiltinCommand::Status)
                } else {
                    owner_deny()
                });
            }
            "important" => {
                if !is_owner {
                    return Some(owner_deny());
                }
                let limit = arg_raw.parse::<usize>().ok().unwrap_or(5).clamp(1, 15);
                return Some(make_builtin(BuiltinCommand::Important { limit }));
            }
            "search" => {
                return Some(if is_owner {
                    make_builtin(BuiltinCommand::Search {
                        query: arg_raw.to_string(),
                    })
                } else {
                    owner_deny()
                });
            }
            "sources" => {
                return Some(if is_owner {
                    make_builtin(BuiltinCommand::Sources)
                } else {
                    owner_deny()
                });
            }
            "persona" => {
                if !is_owner {
                    return Some(owner_deny());
                }
                let selector = if arg_raw.is_empty() {
                    None
                } else {
                    Some(arg_raw.to_string())
                };
                return Some(make_builtin(BuiltinCommand::Persona { selector }));
            }
            "ask" => {
                if !ctx.policy.llm_qa {
                    return Some(BotAction::Reply {
                        target,
                        text: "LLM 问答已关闭".to_string(),
                    });
                }
                if arg_raw.is_empty() {
                    return Some(BotAction::Reply {
                        target,
                        text: format!("用法：{prefix}ask <问题内容>"),
                    });
                }
                return Some(BotAction::LlmQa(QaMessage {
                    conv_key,
                    platform,
                    account,
                    user_text: arg_raw.to_string(),
                    target,
                    is_reset: false,
                    is_owner,
                }));
            }
            _ => {}
        }
    }

    if ctx.policy.llm_qa {
        Some(BotAction::LlmQa(QaMessage {
            conv_key,
            platform,
            account,
            user_text: text,
            target,
            is_reset: false,
            is_owner,
        }))
    } else {
        None
    }
}

/// 异步执行路由产出的机器人动作，所有回复经由收到该消息的实例 `WsSink` 发送并写入 `outbound` 审计日志。
pub async fn execute(
    pool: &SqlitePool,
    llm: Option<&LlmClient>,
    qa_cfg: &QaConfig,
    registry: &OneBotRegistry,
    instance_sink: &WsSink,
    policy: &BotPolicy,
    action: BotAction,
) {
    let sender = Sender::Ws(instance_sink.clone());
    match action {
        BotAction::Reply { target, text } => {
            if let Err(e) = qa::send_and_log(pool, &sender, &target, &text).await {
                tracing::warn!(error = %e, "机器人提示回复发送失败");
            }
        }
        BotAction::Builtin {
            instance_id,
            mode,
            conv_key,
            platform,
            account,
            target,
            command,
            is_owner,
        } => {
            let reply = match run_builtin(
                pool,
                registry,
                policy,
                &instance_id,
                mode,
                &conv_key,
                &platform,
                &account,
                command,
                is_owner,
            )
            .await
            {
                Ok(text) => text,
                Err(e) => {
                    tracing::warn!(error = %e, "内置指令执行失败");
                    format!("指令执行失败：{e}")
                }
            };
            if let Err(e) = qa::send_and_log(pool, &sender, &target, &reply).await {
                tracing::warn!(error = %e, "内置指令回复发送失败");
            }
        }
        BotAction::LlmQa(q) => {
            let Some(client) = llm else {
                let _ =
                    qa::send_and_log(pool, &sender, &q.target, "问答未启用：缺少 LLM 配置").await;
                return;
            };
            match qa::answer(pool, client, &sender, qa_cfg, &q).await {
                Ok(o) => {
                    tracing::info!(persona = %o.persona_id, chars = o.reply.chars().count(), "问答完成");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "问答失败");
                    let _ = qa::send_and_log(pool, &sender, &q.target, "问答失败，稍后再试").await;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_builtin(
    pool: &SqlitePool,
    registry: &OneBotRegistry,
    policy: &BotPolicy,
    instance_id: &str,
    mode: AccountMode,
    conv_key: &str,
    platform: &str,
    account: &str,
    command: BuiltinCommand,
    is_owner: bool,
) -> anyhow::Result<String> {
    let prefix = &policy.command_prefix;
    match command {
        BuiltinCommand::Help => {
            let active = persona::select::resolve(pool, platform, account, conv_key)
                .await
                .map(|p| format!("{}（{}）", p.name, p.persona_id))
                .unwrap_or_else(|_| "默认（default）".to_string());
            Ok(format!(
                "FlashHub v{VERSION} 机器人帮助\n\
                 当前前缀：{prefix} · 实例：{instance_id}（{mode}）\n\
                 生效角色卡：{active}\n\
                 通用指令：\n\
                 - {prefix}help：查看指令帮助\n\
                 - {prefix}ping：连通性探测\n\
                 - {prefix}reset：清空当前会话历史\n\
                 - {prefix}ask <内容>：向 AI 提问\n\
                 管理员指令（仅限管理员）：\n\
                 - {prefix}status：运行状态与在线实例概览\n\
                 - {prefix}important [N]：最近 N 条未处理重要消息（1-15）\n\
                 - {prefix}search <关键词>：检索最近消息（最多 8 条）\n\
                 - {prefix}sources：消息来源统计与列表\n\
                 - {prefix}persona [名称或ID]：查看或切换当前会话角色卡",
                mode = mode.as_str()
            ))
        }
        BuiltinCommand::Ping => Ok(format!("pong · FlashHub v{VERSION}（实例 {instance_id}）")),
        BuiltinCommand::Reset => {
            if conv_key.contains(":group:") && !is_owner {
                return Ok("该指令仅限管理员使用".to_string());
            }
            let n = qa::conv::clear(pool, conv_key).await?;
            Ok(format!("上下文已清空（{n} 条）"))
        }
        BuiltinCommand::Status => {
            if !is_owner {
                return Ok("该指令仅限管理员使用".to_string());
            }
            let counts: (i64, i64, i64, i64) = sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM messages),
                        (SELECT COUNT(*) FROM important),
                        (SELECT COUNT(*) FROM pushes WHERE status = 'pending'),
                        (SELECT COUNT(*) FROM sources WHERE status = 'pending')",
            )
            .fetch_one(pool)
            .await?;
            let cutoff = now_utc_ms().saturating_sub(COLLECTOR_ONLINE_WINDOW_MS);
            let online_collectors: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM collectors WHERE status != 'offline' AND last_seen >= ?1",
            )
            .bind(cutoff)
            .fetch_one(pool)
            .await?;
            let snaps = registry.snapshots().await;
            let inst_desc = if snaps.is_empty() {
                "无".to_string()
            } else {
                snaps
                    .iter()
                    .map(|s| match &s.self_id {
                        Some(uid) => format!("{}({}, QQ:{})", s.id, s.mode.as_str(), uid),
                        None => format!("{}({})", s.id, s.mode.as_str()),
                    })
                    .collect::<Vec<_>>()
                    .join("、")
            };
            Ok(format!(
                "FlashHub v{VERSION} 状态概览\n\
                 在线 OneBot 实例（{}）：{inst_desc}\n\
                 消息：{}\n\
                 重要消息：{}\n\
                 待推送：{}\n\
                 待确认来源：{}\n\
                 在线采集器：{}",
                snaps.len(),
                counts.0,
                counts.1,
                counts.2,
                counts.3,
                online_collectors.0
            ))
        }
        BuiltinCommand::Important { limit } => {
            if !is_owner {
                return Ok("该指令仅限管理员使用".to_string());
            }
            let rows = sqlx::query(
                "SELECT i.score, i.category, i.summary, i.deadline, m.group_name, m.group_id
                 FROM important i
                 JOIN messages m ON m.id = i.message_id
                 WHERE i.handled = 0
                 ORDER BY m.ts DESC, i.created_at DESC, i.id DESC
                 LIMIT ?1",
            )
            .bind(limit.clamp(1, 15) as i64)
            .fetch_all(pool)
            .await?;
            if rows.is_empty() {
                return Ok("暂无未处理的重要消息".to_string());
            }
            let mut lines = Vec::with_capacity(rows.len() + 1);
            lines.push(format!("最近 {} 条未处理重要消息：", rows.len()));
            for (idx, r) in rows.iter().enumerate() {
                let score: f64 = r.try_get("score")?;
                let category: String = r.try_get("category")?;
                let summary: String = r.try_get("summary")?;
                let deadline: Option<String> = r.try_get("deadline")?;
                let group_name: Option<String> = r.try_get("group_name")?;
                let group_id: String = r.try_get("group_id")?;
                let src = group_name
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(group_id);
                let dl = deadline
                    .map(|d| d.trim().to_string())
                    .filter(|d| !d.is_empty())
                    .map(|d| format!(" · 截止：{d}"))
                    .unwrap_or_default();
                lines.push(format!(
                    "{}. [{category} · {score:.2}] {summary}（{src}{dl}）",
                    idx + 1
                ));
            }
            Ok(lines.join("\n"))
        }
        BuiltinCommand::Search { query } => {
            if !is_owner {
                return Ok("该指令仅限管理员使用".to_string());
            }
            let q = query.trim();
            if q.is_empty() {
                return Ok(format!("用法：{prefix}search <关键词>"));
            }
            let args = json!({ "query": q, "limit": 8 }).to_string();
            let raw = qa::tools::execute(pool, "search_messages", &args).await;
            let v: Value = serde_json::from_str(&raw)?;
            if let Some(err) = v.get("error").and_then(Value::as_str) {
                return Ok(format!("搜索失败：{err}"));
            }
            let items = if let Some(arr) = v.as_array() {
                arr.clone()
            } else if let Some(arr) = v.get("items").and_then(Value::as_array) {
                arr.clone()
            } else {
                Vec::new()
            };
            if items.is_empty() {
                return Ok(format!("未找到匹配「{q}」的消息"));
            }
            let mut lines = Vec::with_capacity(items.len() + 1);
            lines.push(format!("搜索「{q}」命中 {} 条：", items.len()));
            for (idx, item) in items.iter().take(8).enumerate() {
                let ts_utc = item.get("ts_utc").and_then(Value::as_str).unwrap_or("");
                let sender = item
                    .get("sender_name")
                    .and_then(Value::as_str)
                    .unwrap_or("未知");
                let group = item
                    .get("group_name")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("group_id").and_then(Value::as_str))
                    .unwrap_or("");
                let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                let snippet: String = text.chars().take(80).collect();
                lines.push(format!(
                    "{}. [{ts_utc}] {group} · {sender}：{snippet}",
                    idx + 1
                ));
            }
            Ok(lines.join("\n"))
        }
        BuiltinCommand::Sources => {
            if !is_owner {
                return Ok("该指令仅限管理员使用".to_string());
            }
            let counts: (i64, i64, i64) = sqlx::query_as(
                "SELECT
                   COALESCE(SUM(CASE WHEN status = 'enabled' THEN 1 ELSE 0 END), 0),
                   COALESCE(SUM(CASE WHEN status = 'pending' THEN 1 ELSE 0 END), 0),
                   COALESCE(SUM(CASE WHEN status = 'ignored' THEN 1 ELSE 0 END), 0)
                 FROM sources",
            )
            .fetch_one(pool)
            .await?;
            let top_rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
                "SELECT platform, scope, external_id, name
                 FROM sources
                 WHERE status = 'enabled'
                 ORDER BY last_seen_at DESC, id DESC
                 LIMIT 10",
            )
            .fetch_all(pool)
            .await?;
            let mut msg = format!(
                "消息来源统计：已启用 {} · 待确认 {} · 已忽略 {}",
                counts.0, counts.1, counts.2
            );
            if top_rows.is_empty() {
                msg.push_str("\n暂无已启用来源");
            } else {
                let names: Vec<String> = top_rows
                    .into_iter()
                    .map(|(platform, scope, external_id, name)| {
                        name.filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| format!("{platform}:{scope}:{external_id}"))
                    })
                    .collect();
                msg.push_str(&format!(
                    "\n前 {} 个已启用来源：{}",
                    names.len(),
                    names.join("、")
                ));
            }
            Ok(msg)
        }
        BuiltinCommand::Persona { selector } => {
            if !is_owner {
                return Ok("该指令仅限管理员使用".to_string());
            }
            let all = persona::store::list(pool).await?;
            if let Some(raw_sel) = selector {
                let sel = raw_sel.trim();
                let matched = all
                    .iter()
                    .find(|p| p.persona_id == sel)
                    .or_else(|| all.iter().find(|p| p.name.trim() == sel))
                    .or_else(|| {
                        all.iter().find(|p| {
                            p.persona_id.eq_ignore_ascii_case(sel)
                                || p.name.trim().eq_ignore_ascii_case(sel)
                        })
                    });
                let Some(chosen) = matched else {
                    return Ok(format!("未找到角色卡「{sel}」"));
                };
                persona::store::upsert_binding(
                    pool,
                    &chosen.persona_id,
                    "conversation",
                    conv_key,
                    100,
                )
                .await
                .map_err(anyhow::Error::msg)?;
                let label = if chosen.name.trim().is_empty() {
                    chosen.persona_id.as_str()
                } else {
                    chosen.name.trim()
                };
                return Ok(format!(
                    "已将当前会话角色卡切换为：{label}（{}）",
                    chosen.persona_id
                ));
            }
            let active = persona::select::resolve(pool, platform, account, conv_key).await?;
            let list_text = if all.is_empty() {
                "无".to_string()
            } else {
                all.iter()
                    .map(|p| {
                        let n = if p.name.trim().is_empty() {
                            p.persona_id.as_str()
                        } else {
                            p.name.trim()
                        };
                        format!("{n}（{}）", p.persona_id)
                    })
                    .collect::<Vec<_>>()
                    .join("、")
            };
            Ok(format!(
                "当前会话生效角色卡：{}（{}）\n可用角色卡：{list_text}",
                active.name, active.persona_id
            ))
        }
    }
}

fn now_utc_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onebot::ws_sink::ActionReq;
    use crate::persona::{PersonaInput, store as persona_store};
    use crate::store;
    use tokio::sync::mpsc;

    fn ev(json_str: &str) -> Event {
        serde_json::from_str(json_str).expect("事件 JSON 应能解析")
    }

    fn base_ctx<'a>(
        mode: AccountMode,
        owner_qq: &'a str,
        policy: &'a BotPolicy,
    ) -> BotRouteContext<'a> {
        BotRouteContext {
            instance_id: "bot-main",
            mode,
            instance_bot_enabled: true,
            owner_qq,
            policy,
        }
    }

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("内存库应能连接");
        store::migrate(&pool).await.expect("迁移应成功");
        persona_store::ensure_default(&pool).await.unwrap();
        pool
    }

    async fn connected_sink() -> (WsSink, u64, tokio::task::JoinHandle<Vec<String>>) {
        let sink = WsSink::new();
        let (tx, mut rx) = mpsc::channel::<ActionReq>(32);
        let conn_id = sink.attach(tx).await;
        let sink_bg = sink.clone();
        let handle = tokio::spawn(async move {
            let mut texts = Vec::new();
            while let Some(req) = rx.recv().await {
                let echo = req
                    .payload
                    .get("echo")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(msg) = req
                    .payload
                    .get("params")
                    .and_then(|p| p.get("message"))
                    .and_then(Value::as_str)
                {
                    texts.push(msg.to_string());
                }
                sink_bg
                    .resolve(
                        &echo,
                        json!({"status":"ok","retcode":0,"data":{"message_id":99}}),
                    )
                    .await;
            }
            texts
        });
        (sink, conn_id, handle)
    }

    #[test]
    fn route_rejects_receive_only_and_disabled_flags() {
        let policy = BotPolicy::default();
        let e = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":10001,"message":[{"type":"text","data":{"text":"/ping"}}]}"#,
        );
        assert!(route(&e, &base_ctx(AccountMode::ReceiveOnly, "10001", &policy)).is_none());

        let mut ctx = base_ctx(AccountMode::Bidirectional, "10001", &policy);
        ctx.instance_bot_enabled = false;
        assert!(route(&e, &ctx).is_none());

        let mut disabled_policy = policy.clone();
        disabled_policy.enabled = false;
        assert!(
            route(
                &e,
                &base_ctx(AccountMode::Bidirectional, "10001", &disabled_policy)
            )
            .is_none()
        );

        // 回环消息（user_id == self_id）硬忽略
        let self_loop = ev(
            r#"{"post_type":"message","message_type":"private","self_id":10001,"user_id":10001,"message":[{"type":"text","data":{"text":"/ping"}}]}"#,
        );
        assert!(
            route(
                &self_loop,
                &base_ctx(AccountMode::Bidirectional, "10001", &policy)
            )
            .is_none()
        );
    }

    #[test]
    fn route_send_only_allows_private_and_gates_group_by_policy() {
        let mut policy = BotPolicy::default();
        let priv_ev = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":10001,"message":[{"type":"text","data":{"text":"/ping"}}]}"#,
        );
        let grp_ev = ev(
            r#"{"post_type":"message","message_type":"group","self_id":200,"user_id":10001,"group_id":888,"message":[{"type":"text","data":{"text":"/ping"}}]}"#,
        );

        assert!(matches!(
            route(&priv_ev, &base_ctx(AccountMode::SendOnly, "10001", &policy)),
            Some(BotAction::Builtin {
                command: BuiltinCommand::Ping,
                ..
            })
        ));
        assert!(route(&grp_ev, &base_ctx(AccountMode::SendOnly, "10001", &policy)).is_none());

        policy.send_only_allow_group = true;
        assert!(matches!(
            route(&grp_ev, &base_ctx(AccountMode::SendOnly, "10001", &policy)),
            Some(BotAction::Builtin {
                command: BuiltinCommand::Ping,
                ..
            })
        ));
    }

    #[test]
    fn route_strips_at_segments_and_cq_codes_and_respects_prefix() {
        let mut policy = BotPolicy {
            command_prefix: "!".into(),
            ..BotPolicy::default()
        };

        // 群聊需要 @ 或前缀
        let plain_grp = ev(
            r#"{"post_type":"message","message_type":"group","self_id":200,"user_id":10001,"group_id":888,"message":[{"type":"text","data":{"text":"今天开会吗"}}]}"#,
        );
        assert!(
            route(
                &plain_grp,
                &base_ctx(AccountMode::Bidirectional, "10001", &policy)
            )
            .is_none()
        );

        // 标准 at 段（字符串 qq）+ 命令
        let at_str = ev(
            r#"{"post_type":"message","message_type":"group","self_id":200,"user_id":10001,"group_id":888,"message":[{"type":"at","data":{"qq":"200"}},{"type":"text","data":{"text":" !HELP"}}]}"#,
        );
        assert!(matches!(
            route(
                &at_str,
                &base_ctx(AccountMode::Bidirectional, "10001", &policy)
            ),
            Some(BotAction::Builtin {
                command: BuiltinCommand::Help,
                ..
            })
        ));

        // 标准 at 段（数字 qq）+ 普通问答
        let at_num = ev(
            r#"{"post_type":"message","message_type":"group","self_id":200,"user_id":10001,"group_id":888,"message":[{"type":"at","data":{"qq":200}},{"type":"text","data":{"text":" 总结今天消息"}}]}"#,
        );
        match route(
            &at_num,
            &base_ctx(AccountMode::Bidirectional, "10001", &policy),
        ) {
            Some(BotAction::LlmQa(q)) => assert_eq!(q.user_text, "总结今天消息"),
            other => panic!("期望 LlmQa，实际 {other:?}"),
        }

        // CQ 码
        let cq = ev(
            r#"{"post_type":"message","message_type":"group","self_id":200,"user_id":10001,"group_id":888,"message":"[CQ:at,qq=200] !important 3"}"#,
        );
        assert!(matches!(
            route(&cq, &base_ctx(AccountMode::Bidirectional, "10001", &policy)),
            Some(BotAction::Builtin {
                command: BuiltinCommand::Important { limit: 3 },
                ..
            })
        ));

        // 关闭 group_require_at_or_prefix 后普通群消息也可触发
        policy.group_require_at_or_prefix = false;
        assert!(matches!(
            route(
                &plain_grp,
                &base_ctx(AccountMode::Bidirectional, "10001", &policy)
            ),
            Some(BotAction::LlmQa(_))
        ));
    }

    #[test]
    fn route_blocks_non_owner_from_sensitive_commands_and_gates_switches() {
        let mut policy = BotPolicy::default();
        let non_owner_status = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":99999,"message":[{"type":"text","data":{"text":"/status"}}]}"#,
        );
        // owner_only = true 时非管理员直接忽略
        assert!(
            route(
                &non_owner_status,
                &base_ctx(AccountMode::Bidirectional, "10001", &policy)
            )
            .is_none()
        );

        // owner_only = false 时非管理员可触发 /ping，但敏感指令被硬拦截
        policy.owner_only = false;
        for cmd in [
            "/status",
            "/important",
            "/search 作业",
            "/sources",
            "/persona",
        ] {
            let e = ev(&format!(
                r#"{{"post_type":"message","message_type":"private","self_id":200,"user_id":99999,"message":[{{"type":"text","data":{{"text":"{cmd}"}}}}]}}"#
            ));
            match route(&e, &base_ctx(AccountMode::Bidirectional, "10001", &policy)) {
                Some(BotAction::Reply { text, .. }) => assert_eq!(text, "该指令仅限管理员使用"),
                other => panic!("{cmd} 应被拒绝，实际 {other:?}"),
            }
        }
        let non_owner_ping = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":99999,"message":[{"type":"text","data":{"text":"/ping"}}]}"#,
        );
        assert!(matches!(
            route(
                &non_owner_ping,
                &base_ctx(AccountMode::Bidirectional, "10001", &policy)
            ),
            Some(BotAction::Builtin {
                command: BuiltinCommand::Ping,
                is_owner: false,
                ..
            })
        ));

        // 群内非管理员 /reset 拒绝，私聊非管理员 /reset 放行
        let non_owner_group_reset = ev(
            r#"{"post_type":"message","message_type":"group","self_id":200,"user_id":99999,"group_id":888,"message":[{"type":"text","data":{"text":"/reset"}}]}"#,
        );
        match route(
            &non_owner_group_reset,
            &base_ctx(AccountMode::Bidirectional, "10001", &policy),
        ) {
            Some(BotAction::Reply { text, .. }) => assert_eq!(text, "该指令仅限管理员使用"),
            other => panic!("群内非管理员 /reset 应被拒绝，实际 {other:?}"),
        }
        let non_owner_private_reset = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":99999,"message":[{"type":"text","data":{"text":"/reset"}}]}"#,
        );
        assert!(matches!(
            route(
                &non_owner_private_reset,
                &base_ctx(AccountMode::Bidirectional, "10001", &policy)
            ),
            Some(BotAction::Builtin {
                command: BuiltinCommand::Reset,
                is_owner: false,
                ..
            })
        ));

        // builtin_commands = false, llm_qa = true -> /ping 走 LLM QA
        let mut no_builtin = BotPolicy {
            builtin_commands: false,
            llm_qa: true,
            ..BotPolicy::default()
        };
        let owner_ping = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":10001,"message":[{"type":"text","data":{"text":"/ping"}}]}"#,
        );
        match route(
            &owner_ping,
            &base_ctx(AccountMode::Bidirectional, "10001", &no_builtin),
        ) {
            Some(BotAction::LlmQa(q)) => assert_eq!(q.user_text, "/ping"),
            other => panic!("期望走 LlmQa，实际 {other:?}"),
        }

        // builtin_commands = false, llm_qa = false -> 全部忽略
        no_builtin.llm_qa = false;
        assert!(
            route(
                &owner_ping,
                &base_ctx(AccountMode::Bidirectional, "10001", &no_builtin)
            )
            .is_none()
        );

        // builtin_commands = true, llm_qa = false -> 内置命令有效，普通文本忽略，/ask 提示已关闭
        let no_llm = BotPolicy {
            builtin_commands: true,
            llm_qa: false,
            ..BotPolicy::default()
        };
        assert!(matches!(
            route(
                &owner_ping,
                &base_ctx(AccountMode::Bidirectional, "10001", &no_llm)
            ),
            Some(BotAction::Builtin {
                command: BuiltinCommand::Ping,
                ..
            })
        ));
        let ask_ev = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":10001,"message":[{"type":"text","data":{"text":"/ask 你好"}}]}"#,
        );
        match route(
            &ask_ev,
            &base_ctx(AccountMode::Bidirectional, "10001", &no_llm),
        ) {
            Some(BotAction::Reply { text, .. }) => assert_eq!(text, "LLM 问答已关闭"),
            other => panic!("期望 /ask 返回关闭提示，实际 {other:?}"),
        }
        let plain_ev = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":10001,"message":[{"type":"text","data":{"text":"你好"}}]}"#,
        );
        assert!(
            route(
                &plain_ev,
                &base_ctx(AccountMode::Bidirectional, "10001", &no_llm)
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn execute_all_builtin_commands_and_audit_outbound() {
        let pool = test_pool().await;
        let now = now_utc_ms();

        // 准备来源、消息、重要消息、采集器、角色卡、会话历史
        sqlx::query(
            "INSERT INTO sources (platform, scope, external_id, name, status, last_seen_at, message_count)
             VALUES ('qq', 'group', '555001', '计科通知群', 'enabled', ?1, 3),
                    ('qq', 'group', '555002', '未知新群', 'pending', ?2, 1)",
        )
        .bind(now)
        .bind(now - 1000)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO messages (platform, self_id, group_id, group_name, sender_id, sender_name, message_id, text, ts)
             VALUES ('qq', '200', '555001', '计科通知群', 'u1', '班长', 'm1', '周五前提交操作系统实验报告', ?1),
                    ('qq', '200', '555001', '计科通知群', 'u2', '老师', 'm2', '已处理过的旧通知', ?2)",
        )
        .bind(now - 2000)
        .bind(now - 5000)
        .execute(&pool)
        .await
        .unwrap();

        let m1_id: i64 = sqlx::query_scalar("SELECT id FROM messages WHERE message_id = 'm1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let m2_id: i64 = sqlx::query_scalar("SELECT id FROM messages WHERE message_id = 'm2'")
            .fetch_one(&pool)
            .await
            .unwrap();

        sqlx::query(
            "INSERT INTO important (message_id, score, category, summary, action, deadline, notified, handled, created_at)
             VALUES (?1, 0.95, '作业', '提交操作系统实验报告', '上传 PDF', '2026-12-12', 0, 0, ?3),
                    (?2, 0.80, '通知', '旧通知', NULL, NULL, 1, 1, ?3)",
        )
        .bind(m1_id)
        .bind(m2_id)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO collectors (name, platform, last_seen, status) VALUES ('win-pc', 'wechat', ?1, 'online')",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();

        persona_store::create(
            &pool,
            &PersonaInput {
                persona_id: Some("study".into()),
                name: Some("学习搭子".into()),
                system_prompt: "你是学习助手".into(),
                begin_dialogs: vec![],
                tools: None,
                skills: None,
                custom_error_message: None,
                folder_id: None,
                sort_order: None,
            },
        )
        .await
        .unwrap();

        qa::conv::append(&pool, "qq:200:private:10001", "user", "hi")
            .await
            .unwrap();

        let reg = OneBotRegistry::new();
        let (sink, sink_conn_id, rec_handle) = connected_sink().await;
        let (reg_tx, _reg_rx) = mpsc::channel(8);
        let (_s, conn_id) = reg
            .register(
                "bot-main",
                AccountMode::Bidirectional,
                true,
                true,
                Some(reg_tx),
            )
            .await;
        reg.update_self_id("bot-main", "200").await;

        let policy = BotPolicy::default();
        let qa_cfg = QaConfig::default();
        let ctx = base_ctx(AccountMode::Bidirectional, "10001", &policy);

        for cmd_text in [
            "/help",
            "/ping",
            "/status",
            "/important 5",
            "/search 操作系统",
            "/sources",
            "/persona",
            "/persona 学习搭子",
            "/reset",
        ] {
            let e = ev(&format!(
                r#"{{"post_type":"message","message_type":"private","self_id":200,"user_id":10001,"message":[{{"type":"text","data":{{"text":"{cmd_text}"}}}}]}}"#
            ));
            let action = route(&e, &ctx).expect("命令应命中");
            execute(&pool, None, &qa_cfg, &reg, &sink, &policy, action).await;
        }

        // persona 绑定已落入 conversation 作用域
        let bound = persona_store::binding_persona(&pool, "conversation", "qq:200:private:10001")
            .await
            .unwrap();
        assert_eq!(bound.as_deref(), Some("study"));

        // reset 已清空历史
        assert!(
            qa::conv::recent(&pool, "qq:200:private:10001", 10)
                .await
                .unwrap()
                .is_empty()
        );

        // 检查所有回复与 outbound 审计
        sink.detach(sink_conn_id).await;
        let sent_texts = rec_handle.await.unwrap();
        assert_eq!(sent_texts.len(), 9);
        assert!(sent_texts[0].contains("FlashHub v"));
        assert!(sent_texts[0].contains("当前前缀：/"));
        assert_eq!(
            sent_texts[1],
            format!("pong · FlashHub v{VERSION}（实例 bot-main）")
        );
        assert!(sent_texts[2].contains("bot-main(bidirectional, QQ:200)"));
        assert!(sent_texts[2].contains("在线采集器：1"));
        assert!(sent_texts[3].contains("提交操作系统实验报告"));
        assert!(!sent_texts[3].contains("旧通知"));
        assert!(sent_texts[4].contains("操作系统实验报告"));
        assert!(sent_texts[5].contains("已启用 1 · 待确认 1"));
        assert!(sent_texts[5].contains("计科通知群"));
        assert!(sent_texts[6].contains("可用角色卡："));
        assert!(sent_texts[7].contains("学习搭子（study）"));
        assert!(sent_texts[8].contains("上下文已清空（1 条）"));

        let audit = crate::outbound::recent(&pool, 20).await.unwrap();
        assert_eq!(audit.len(), 9);
        assert!(
            audit
                .iter()
                .all(|row| row.status == "sent" && row.kind == "qa")
        );

        reg.unregister("bot-main", conn_id).await;
    }

    #[tokio::test]
    async fn bot_execute_disables_llm_tools_for_non_owner_and_enables_for_owner() {
        use std::collections::VecDeque;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_bg = recorded.clone();
        let queue = Arc::new(Mutex::new(VecDeque::from(vec![
            json!({"choices":[{"message":{"role":"assistant","content":"普通回答"}}]}),
            json!({"choices":[{"message":{"role":"assistant","content":"ask回答"}}]}),
            json!({"choices":[{"message":{"role":"assistant","content":"管理员回答"}}]}),
        ])));
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = stream.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break 0;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                if header_end == 0 {
                    continue;
                }
                let header = String::from_utf8_lossy(&buf[..header_end]);
                let content_len = header
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + content_len {
                    let n = stream.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body: Value =
                    serde_json::from_slice(&buf[header_end..header_end + content_len]).unwrap();
                recorded_bg.lock().unwrap().push(body);
                let next = queue.lock().unwrap().pop_front().unwrap();
                let payload = next.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let pool = test_pool().await;
        let reg = OneBotRegistry::new();
        let (sink, sink_conn_id, rec_handle) = connected_sink().await;
        let llm = LlmClient::new(
            format!("http://{addr}/v1"),
            "sk-test",
            "mock-model",
            Duration::from_secs(5),
        )
        .unwrap();
        let qa_cfg = QaConfig::default();
        let policy = BotPolicy {
            owner_only: false,
            ..BotPolicy::default()
        };
        let ctx = base_ctx(AccountMode::Bidirectional, "10001", &policy);

        // 1. 非管理员普通对话
        let non_owner_plain = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":99999,"message":[{"type":"text","data":{"text":"你好，聊聊"}}]}"#,
        );
        let a1 = route(&non_owner_plain, &ctx).unwrap();
        execute(&pool, Some(&llm), &qa_cfg, &reg, &sink, &policy, a1).await;

        // 2. 非管理员 /ask 问答
        let non_owner_ask = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":99999,"message":[{"type":"text","data":{"text":"/ask 今天有什么重要消息"}}]}"#,
        );
        let a2 = route(&non_owner_ask, &ctx).unwrap();
        execute(&pool, Some(&llm), &qa_cfg, &reg, &sink, &policy, a2).await;

        // 3. 管理员普通对话
        let owner_plain = ev(
            r#"{"post_type":"message","message_type":"private","self_id":200,"user_id":10001,"message":[{"type":"text","data":{"text":"今天有什么重要消息"}}]}"#,
        );
        let a3 = route(&owner_plain, &ctx).unwrap();
        execute(&pool, Some(&llm), &qa_cfg, &reg, &sink, &policy, a3).await;

        sink.detach(sink_conn_id).await;
        let sent_texts = rec_handle.await.unwrap();
        assert_eq!(sent_texts, vec!["普通回答", "ask回答", "管理员回答"]);

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(
            reqs[0].get("tools").is_none(),
            "非管理员普通对话不能传 tools"
        );
        assert!(reqs[1].get("tools").is_none(), "非管理员 /ask 不能传 tools");
        assert!(
            reqs[2]
                .get("tools")
                .and_then(|t| t.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false),
            "管理员请求应携带 tools"
        );

        srv.abort();
    }
}
