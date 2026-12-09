//! OpenAI 兼容的对话客户端（只用到 chat/completions）。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

/// OpenCode 官方会话头名称。
pub const OPENCODE_SESSION_HEADER: &str = "x-opencode-session";

/// 未指定业务会话时发往 OpenCode 的兜底会话 ID。
///
/// 保证请求永不因缺少 `x-opencode-session` 而被拒（上游对缺失该头返回 400）。
pub const DEFAULT_OPENCODE_SESSION: &str = "flashhub-default";

/// 判断端点是否属于 OpenCode（`opencode.ai` 及其子域）。
///
/// 只按解析后的 host 精确匹配，**绝不做子串匹配**：`https://opencode.ai.evil.example/v1`
/// 与 `https://not-opencode.ai/v1` 都必须判为 `false`，避免把会话头发给无关第三方。
pub fn is_opencode_host(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    // 只有真正可用的 HTTP(S) 端点才谈得上「发往 OpenCode」，其余 scheme 一律不认。
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "opencode.ai" || host.ends_with(".opencode.ai")
}

/// 解析并校验用户填写的 LLM 端点地址。
///
/// 只接受 `http://` / `https://` 且带非空主机；**拒绝内嵌 `user:pass@` 凭据**——
/// 凭据放在 URL 里既会被上游日志记录，也容易顺着错误信息漏进面板。
pub fn parse_base_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("模型地址不能为空".to_string());
    }
    let url = reqwest::Url::parse(trimmed).map_err(|e| format!("模型地址格式无效: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("模型地址必须以 http:// 或 https:// 开头".to_string());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("模型地址缺少有效主机名".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("模型地址不允许内嵌用户名或密码".to_string());
    }
    Ok(url)
}

/// 把任意字符串收敛成纯 ASCII 片段：仅保留字母数字（转小写），其余折叠为单个 `-`。
fn ascii_slug(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_dash = false;
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c.to_ascii_lowercase());
        } else {
            pending_dash = true;
        }
    }
    if out.is_empty() {
        fallback.to_string()
    } else {
        out
    }
}

/// 由命名空间与业务种子派生**确定性匿名**会话 ID：`flashhub-{namespace}-{hex16}`。
///
/// 只取 SHA-256 摘要前 16 位十六进制，因此群号、会话键、用户名等 PII 绝不会出现在
/// HTTP 头里；同一业务对象每次都会得到同一个 ID，上游的会话粘滞与缓存命中保持一致。
pub fn make_session_id(namespace: &str, seed: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(namespace.as_bytes());
    hasher.update(b"\x1f");
    hasher.update(seed.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!(
        "flashhub-{}-{}",
        ascii_slug(namespace, "session"),
        &digest[..16]
    )
}

/// 需要附带会话头时返回 `(头名, 头值)`，非 OpenCode 端点一律返回 `None`。
///
/// 头值只接受可见 ASCII：调用方传入可疑 ID 时回退到 `flashhub-default`，
/// 避免把换行等非法字节拼进请求头。
pub(crate) fn session_header(base_url: &str, session_id: &str) -> Option<(&'static str, String)> {
    if !is_opencode_host(base_url) {
        return None;
    }
    let trimmed = session_id.trim();
    let usable = !trimmed.is_empty() && trimmed.bytes().all(|b| (0x21..=0x7e).contains(&b));
    let value = if usable {
        trimmed.to_string()
    } else {
        DEFAULT_OPENCODE_SESSION.to_string()
    };
    Some((OPENCODE_SESSION_HEADER, value))
}

/// 一条对话消息，对应 OpenAI chat/completions 的 messages 元素。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatTurn {
    pub role: String,
    pub content: String,
}

impl ChatTurn {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

/// OpenAI `tools` 数组中单个 function 工具定义。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolFunctionDef,
}

/// OpenAI `tools[].function` 元数据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolFunctionDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl ToolDef {
    pub fn function(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
    ) -> Self {
        Self {
            kind: "function".to_string(),
            function: ToolFunctionDef {
                name: name.into(),
                description: description.into(),
                parameters,
            },
        }
    }
}

/// 模型返回的单次工具调用请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// 支持工具调用循环的完整对话消息（system / user / assistant / tool）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: String,
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: Some(content.into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: Some(content.into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: Some(content.into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn assistant_tool_calls(content: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: "assistant".into(),
            content,
            tool_calls,
            tool_call_id: None,
        }
    }

    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: Some(content.into()),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
        }
    }

    fn to_json(&self) -> Value {
        if self.role == "tool" {
            return json!({
                "role": "tool",
                "tool_call_id": self.tool_call_id.as_deref().unwrap_or(""),
                "content": self.content.as_deref().unwrap_or(""),
            });
        }
        if self.role == "assistant" && !self.tool_calls.is_empty() {
            let calls: Vec<Value> = self
                .tool_calls
                .iter()
                .map(|tc| {
                    json!({
                        "id": tc.id,
                        "type": "function",
                        "function": {
                            "name": tc.name,
                            "arguments": tc.arguments,
                        }
                    })
                })
                .collect();
            return json!({
                "role": "assistant",
                "content": self.content,
                "tool_calls": calls,
            });
        }
        json!({
            "role": self.role,
            "content": self.content.as_deref().unwrap_or(""),
        })
    }
}

impl From<&ChatTurn> for ChatMessage {
    fn from(turn: &ChatTurn) -> Self {
        Self {
            role: turn.role.clone(),
            content: Some(turn.content.clone()),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
}

impl From<ChatTurn> for ChatMessage {
    fn from(turn: ChatTurn) -> Self {
        Self {
            role: turn.role,
            content: Some(turn.content),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
}

/// 带工具支持的 chat/completions 响应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatReply {
    Text(String),
    ToolCalls {
        content: Option<String>,
        tool_calls: Vec<ToolCall>,
    },
}

#[derive(Clone)]
pub struct LlmClient {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    /// 发往 OpenCode 端点时携带的匿名业务会话 ID；其它端点不使用。
    session_id: String,
}

impl LlmClient {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
        timeout: Duration,
    ) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(10))
            // 诚实声明自身身份，绝不伪装任何第三方客户端。
            .user_agent(format!("FlashHub/{}", crate::VERSION))
            .build()?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            model: model.into(),
            session_id: DEFAULT_OPENCODE_SESSION.to_string(),
        })
    }

    /// 派生一个只替换会话 ID 的轻量副本：`reqwest::Client` 内部是 `Arc`，连接池与全部配置共享。
    pub fn with_session(&self, session_id: impl Into<String>) -> Self {
        let mut next = self.clone();
        next.session_id = session_id.into();
        next
    }

    /// 多轮对话：按 turns 顺序发送，返回 content 原文。
    pub async fn chat_turns(&self, turns: &[ChatTurn]) -> anyhow::Result<String> {
        let messages: Vec<Value> = turns
            .iter()
            .map(|t| json!({ "role": t.role, "content": t.content }))
            .collect();
        let body = json!({
            "model": self.model,
            "temperature": 0.7,
            "messages": messages,
        });
        let text = self.post_completions(&body).await?;
        let v: Value = serde_json::from_str(&text)?;
        let content = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("响应缺少 choices[0].message.content"))?;
        Ok(content.to_string())
    }

    /// 带可选 tools 定义的多轮对话：支持返回文本或结构化 tool_calls。
    pub async fn chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDef],
    ) -> anyhow::Result<ChatReply> {
        let msg_json: Vec<Value> = messages.iter().map(ChatMessage::to_json).collect();
        let mut body = json!({
            "model": self.model,
            "temperature": 0.7,
            "messages": msg_json,
        });
        if !tools.is_empty() {
            body["tools"] = serde_json::to_value(tools)?;
            body["tool_choice"] = json!("auto");
        }
        let text = self.post_completions(&body).await?;
        parse_chat_reply(&text)
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// 返回 choices[0].message.content 原文。
    pub async fn chat(&self, system: &str, user: &str) -> anyhow::Result<String> {
        let body = json!({
            "model": self.model,
            "temperature": 0,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ]
        });

        let text = self.post_completions(&body).await?;
        let v: Value = serde_json::from_str(&text)?;
        let content = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("响应缺少 choices[0].message.content"))?;
        Ok(content.to_string())
    }

    /// 最小连通性探测：向 `{base_url}/chat/completions` 发一条 `ping`，
    /// 返回模型回包内容的修剪预览（最多 80 字符）。
    ///
    /// 上游返回非 2xx 时直接透出状态码与截断后的响应体，供面板排障。
    /// 刻意**既不发送 `temperature` 也不发送 `max_tokens`**：新版推理模型不接受自定义
    /// 温度，部分模型还会把 `max_tokens` 判为「Unsupported parameter」。只保留最小必需字段，
    /// 才能让探测真的只验证「地址 + 密钥 + 模型名」是否可用。
    pub async fn probe(&self) -> anyhow::Result<String> {
        const PROBE_SESSION_ID: &str = "flashhub-probe";
        let body = json!({
            "model": self.model,
            "messages": [{ "role": "user", "content": "Reply with OK." }],
        });
        let scoped = self.with_session(PROBE_SESSION_ID);
        let text = scoped.post_completions(&body).await?;
        let preview = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("message"))
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .unwrap_or(text);
        Ok(truncate(preview.trim(), 80))
    }

    async fn post_completions(&self, body: &Value) -> anyhow::Result<String> {
        let url = format!("{}/chat/completions", self.base_url);
        let mut req = self.http.post(url).bearer_auth(&self.api_key).json(body);
        // OpenCode 官方要求带稳定会话头；其它端点绝不发送。
        if let Some((name, value)) = session_header(&self.base_url, &self.session_id) {
            req = req.header(name, value);
        }
        let resp = req.send().await?;

        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("LLM 返回 {}: {}", status, truncate(&text, 300));
        }
        Ok(text)
    }
}

fn parse_chat_reply(raw: &str) -> anyhow::Result<ChatReply> {
    let v: Value = serde_json::from_str(raw)?;
    let msg = v
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .ok_or_else(|| anyhow::anyhow!("响应缺少 choices[0].message"))?;

    if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array)
        && !calls.is_empty()
    {
        let mut parsed = Vec::with_capacity(calls.len());
        for call in calls {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("tool_calls 缺少有效 id"))?
                .to_string();
            let func = call
                .get("function")
                .ok_or_else(|| anyhow::anyhow!("tool_calls 缺少 function"))?;
            let name = func
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("tool_calls 缺少有效 function.name"))?
                .to_string();
            let arguments = match func.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => "{}".to_string(),
                Some(other) => serde_json::to_string(other)?,
            };
            parsed.push(ToolCall {
                id,
                name,
                arguments,
            });
        }
        let content = msg
            .get("content")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        return Ok(ChatReply::ToolCalls {
            content,
            tool_calls: parsed,
        });
    }

    let content = msg
        .get("content")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("响应缺少有效 choices[0].message.content"))?;
    Ok(ChatReply::Text(content.to_string()))
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_and_tool_calls_with_object_or_string_args() {
        let text_json = r#"{"choices":[{"message":{"role":"assistant","content":"你好"}}]}"#;
        assert_eq!(
            parse_chat_reply(text_json).expect("文本应解析"),
            ChatReply::Text("你好".to_string())
        );

        let tool_json = r#"{
            "choices":[{
                "message":{
                    "role":"assistant",
                    "content":null,
                    "tool_calls":[
                        {"id":"c1","type":"function","function":{"name":"list_sources","arguments":"{}"}},
                        {"id":"c2","type":"function","function":{"name":"search_messages","arguments":{"query":"开会","limit":5}}}
                    ]
                }
            }]
        }"#;
        let reply = parse_chat_reply(tool_json).expect("tool_calls 应解析");
        match reply {
            ChatReply::ToolCalls {
                content,
                tool_calls,
            } => {
                assert!(content.is_none());
                assert_eq!(tool_calls.len(), 2);
                assert_eq!(tool_calls[0].id, "c1");
                assert_eq!(tool_calls[0].name, "list_sources");
                assert_eq!(tool_calls[0].arguments, "{}");
                assert_eq!(tool_calls[1].id, "c2");
                assert_eq!(tool_calls[1].name, "search_messages");
                let parsed: Value = serde_json::from_str(&tool_calls[1].arguments).unwrap();
                assert_eq!(parsed["query"], "开会");
                assert_eq!(parsed["limit"], 5);
            }
            other => panic!("意外响应类型: {other:?}"),
        }
    }

    #[test]
    fn empty_content_without_tool_calls_returns_error() {
        let empty = r#"{"choices":[{"message":{"role":"assistant","content":"  "}}]}"#;
        assert!(parse_chat_reply(empty).is_err());

        let null_content =
            r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[]}}]}"#;
        assert!(parse_chat_reply(null_content).is_err());
    }

    #[test]
    fn chat_message_serializes_openai_shapes() {
        let turn = ChatTurn::user("hi");
        let msg = ChatMessage::from(&turn);
        assert_eq!(msg.to_json(), json!({"role": "user", "content": "hi"}));

        let asst = ChatMessage::assistant_tool_calls(
            None,
            vec![ToolCall {
                id: "call_1".into(),
                name: "list_sources".into(),
                arguments: "{}".into(),
            }],
        );
        let j = asst.to_json();
        assert_eq!(j["role"], "assistant");
        assert!(j["content"].is_null());
        assert_eq!(j["tool_calls"][0]["id"], "call_1");
        assert_eq!(j["tool_calls"][0]["type"], "function");
        assert_eq!(j["tool_calls"][0]["function"]["name"], "list_sources");

        let tool = ChatMessage::tool("call_1", "[]");
        assert_eq!(
            tool.to_json(),
            json!({"role": "tool", "tool_call_id": "call_1", "content": "[]"})
        );
    }

    /// 端点地址校验：只放行 http(s) + 有效主机，且拒绝内嵌 `user:pass@` 凭据。
    #[test]
    fn parse_base_url_accepts_plain_http_endpoints_and_rejects_credentials() {
        for ok in [
            "https://api.example.com/v1",
            "http://127.0.0.1:11434/v1",
            "  https://hub.example/v1/  ",
            "https://opencode.ai/zen/go/v1",
        ] {
            assert!(parse_base_url(ok).is_ok(), "{ok} 应通过校验");
        }

        // 内嵌凭据（用户名 / 密码 / 两者）一律拒绝，绝不把凭据带进后续请求与日志
        for bad in [
            "https://user:secret@api.example.com/v1",
            "https://user@api.example.com/v1",
            "https://:secret@api.example.com/v1",
        ] {
            let err = parse_base_url(bad).expect_err("携带凭据的地址必须被拒绝");
            assert!(!err.contains("secret"), "错误信息不得回显凭据，实际：{err}");
        }

        for bad in [
            "ftp://api.example.com/v1",
            "api.example.com/v1",
            "https://",
            "",
        ] {
            assert!(parse_base_url(bad).is_err(), "{bad:?} 应被拒绝");
        }
    }

    /// 本地回环桩：接受一次连接，记录请求路径、请求体与原始请求头，返回固定状态码与响应体。
    async fn spawn_stub(
        status_line: &'static str,
        body: String,
    ) -> (String, tokio::task::JoinHandle<(String, Value, String)>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定回环端口失败");
        let addr = listener.local_addr().expect("读取回环地址失败");
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("接受连接失败");
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut tmp).await.expect("读取请求失败");
                assert!(n > 0, "连接在请求头完成前关闭");
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let header = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let content_len = header
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            while buf.len() < header_end + content_len {
                let n = stream.read(&mut tmp).await.expect("读取请求体失败");
                assert!(n > 0, "请求体未读完连接即关闭");
                buf.extend_from_slice(&tmp[..n]);
            }
            let path = header
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or_default()
                .to_string();
            let sent: Value = serde_json::from_slice(&buf[header_end..header_end + content_len])
                .expect("探测请求体应为合法 JSON");

            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(resp.as_bytes())
                .await
                .expect("写回响应失败");
            stream.shutdown().await.expect("关闭连接失败");
            (path, sent, header)
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn probe_sends_minimal_ping_and_returns_trimmed_preview() {
        let (base, srv) = spawn_stub(
            "200 OK",
            r#"{"choices":[{"message":{"role":"assistant","content":"  pong  "}}]}"#.to_string(),
        )
        .await;
        let llm = LlmClient::new(&base, "sk-test", "probe-model", Duration::from_secs(5))
            .expect("构造客户端失败");

        let preview = llm.probe().await.expect("探测应成功");
        assert_eq!(preview, "pong");

        let (path, body, headers) = srv.await.expect("桩服务异常");
        assert_eq!(path, "/chat/completions");
        assert_eq!(body["model"], "probe-model");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "Reply with OK.");
        // 探测只保留最小必需字段：temperature 与 max_tokens 都会让部分新版模型直接拒答
        for unsupported in ["temperature", "max_tokens"] {
            assert!(
                body.get(unsupported).is_none(),
                "探测请求不应携带 {unsupported}，实际：{body}"
            );
        }
        let lowered = headers.to_ascii_lowercase();
        assert!(
            lowered.contains("user-agent: flashhub/"),
            "User-Agent 必须诚实声明自身身份，实际请求头：{headers}"
        );
        // 非 OpenCode 端点绝不附加官方会话头
        assert!(
            !lowered.contains(OPENCODE_SESSION_HEADER),
            "非 opencode.ai 端点不应带会话头，实际请求头：{headers}"
        );
    }

    #[tokio::test]
    async fn probe_success_preview_is_capped_at_eighty_chars() {
        let long = "字".repeat(200);
        let payload =
            format!(r#"{{"choices":[{{"message":{{"role":"assistant","content":"{long}"}}}}]}}"#);
        let (base, srv) = spawn_stub("200 OK", payload).await;
        let llm = LlmClient::new(&base, "sk-test", "probe-model", Duration::from_secs(5))
            .expect("构造客户端失败");

        let preview = llm.probe().await.expect("探测应成功");
        assert_eq!(preview.chars().count(), 80);
        assert!(srv.await.is_ok());
    }

    /// OpenCode 主机识别：只认 `opencode.ai` 与其子域，绝不做子串匹配。
    #[test]
    fn is_opencode_host_matches_only_real_opencode_domains() {
        for host_url in [
            "https://opencode.ai/zen/go/v1",
            "https://opencode.ai/inference/go/v1",
            "https://opencode.ai",
            "https://api.opencode.ai/v1",
            "https://openCode.AI/v1",
            "  https://opencode.ai/zen/go/v1  ",
        ] {
            assert!(is_opencode_host(host_url), "{host_url} 应识别为 OpenCode");
        }

        for other in [
            // 把 opencode.ai 塞进别的域名，绝不能被宽松子串匹配放过
            "https://evil-opencode.ai.example.com/v1",
            "https://opencode.ai.evil.example/v1",
            "https://notopencode.ai/v1",
            "https://api.hub.example/v1",
            "https://api.openai.com/v1",
            "http://127.0.0.1:8080/v1",
            "http://localhost:11434/v1",
            "",
            "   ",
            "not-a-url",
            "ftp://opencode.ai/v1",
        ] {
            assert!(!is_opencode_host(other), "{other:?} 不应识别为 OpenCode");
        }
    }

    /// 匿名会话 ID 必须确定性、严格 ASCII、且绝不把业务种子原样带出。
    #[test]
    fn make_session_id_is_stable_ascii_and_pii_free() {
        let group_id = "555001";
        let sender = "张三丰";
        let first = make_session_id("judge", &format!("{group_id}:{sender}"));
        let second = make_session_id("judge", &format!("{group_id}:{sender}"));

        assert_eq!(first, second, "同一业务对象必须得到同一会话 ID");
        assert!(first.starts_with("flashhub-judge-"));
        let suffix = first.strip_prefix("flashhub-judge-").expect("前缀应完整");
        assert_eq!(suffix.len(), 16, "摘要必须是 16 位十六进制");
        assert!(suffix.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(first.is_ascii(), "会话 ID 必须是严格 ASCII：{first}");
        assert!(!first.contains(group_id), "不得泄露群号：{first}");
        assert!(!first.contains(sender), "不得泄露用户名：{first}");

        // 命名空间与种子任一处变化都会改变结果
        assert_ne!(
            first,
            make_session_id("qa", &format!("{group_id}:{sender}"))
        );
        assert_ne!(first, make_session_id("judge", "555002"));

        // 非 ASCII / 标点命名空间被收敛成安全片段，空命名空间回退固定串
        let odd = make_session_id("判 定/QA", "seed");
        assert!(odd.is_ascii(), "命名空间必须收敛为 ASCII：{odd}");
        assert!(odd.starts_with("flashhub-"));
        assert!(make_session_id("", "seed").starts_with("flashhub-session-"));
    }

    /// 会话头只在 OpenCode 端点上出现，且非法头值回退到默认值。
    #[test]
    fn session_header_is_scoped_to_opencode_hosts_and_sanitized() {
        let header = session_header(
            "https://opencode.ai/zen/go/v1",
            "flashhub-judge-0123456789abcdef",
        )
        .expect("OpenCode 端点必须附加会话头");
        assert_eq!(header.0, OPENCODE_SESSION_HEADER);
        assert_eq!(header.1, "flashhub-judge-0123456789abcdef");

        assert!(
            session_header("https://api.hub.example/v1", "whatever").is_none(),
            "非 OpenCode 端点绝不能带会话头"
        );
        assert!(session_header("http://127.0.0.1:11434/v1", "whatever").is_none());

        // 空值 / 含控制字符或空格的会话 ID 一律回退默认值，避免拼出非法请求头
        for bad in ["", "   ", "has space", "line\nbreak", "带中文", "tab\there"] {
            let (_, value) =
                session_header("https://opencode.ai/v1", bad).expect("OpenCode 端点必须带会话头");
            assert_eq!(value, DEFAULT_OPENCODE_SESSION, "{bad:?} 应回退默认值");
        }
        // 未显式指定会话时同样回退默认值
        let llm = LlmClient::new(
            "https://opencode.ai/zen/go/v1",
            "sk-test",
            "m",
            Duration::from_secs(1),
        )
        .expect("构造客户端失败");
        assert_eq!(
            session_header("https://opencode.ai/zen/go/v1", &llm.session_id)
                .map(|(_, value)| value)
                .as_deref(),
            Some(DEFAULT_OPENCODE_SESSION)
        );
    }

    #[tokio::test]
    async fn probe_propagates_upstream_error_status_and_body() {
        let (base, srv) = spawn_stub(
            "400 Bad Request",
            r#"{"error":{"message":"model_not_found","type":"invalid_request_error"}}"#.to_string(),
        )
        .await;
        let llm = LlmClient::new(&base, "sk-test", "probe-model", Duration::from_secs(5))
            .expect("构造客户端失败");

        let err = llm.probe().await.expect_err("400 必须报错");
        let msg = err.to_string();
        assert!(msg.contains("400"), "错误信息应带状态码，实际: {msg}");
        assert!(
            msg.contains("model_not_found"),
            "错误信息应带上游响应体，实际: {msg}"
        );
        assert!(
            !msg.contains("sk-test"),
            "错误信息绝不泄露密钥，实际: {msg}"
        );
        assert!(srv.await.is_ok());
    }
}
