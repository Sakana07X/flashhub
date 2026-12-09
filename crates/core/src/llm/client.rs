//! OpenAI 兼容的对话客户端（只用到 chat/completions）。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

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
        })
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
    pub async fn probe(&self) -> anyhow::Result<String> {
        let body = json!({
            "model": self.model,
            "temperature": 0.0,
            "max_tokens": 16,
            "messages": [{ "role": "user", "content": "ping" }],
        });
        let text = self.post_completions(&body).await?;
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
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.api_key)
            .json(body)
            .send()
            .await?;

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

    /// 本地回环桩：接受一次连接，记录请求方法与请求体，返回固定状态码与响应体。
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
            let user_agent = header
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("user-agent")
                        .then(|| v.trim().to_string())
                })
                .unwrap_or_default();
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
            (path, sent, user_agent)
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

        let (path, body, user_agent) = srv.await.expect("桩服务异常");
        assert_eq!(path, "/chat/completions");
        assert_eq!(body["model"], "probe-model");
        assert_eq!(body["max_tokens"], 16);
        assert_eq!(body["temperature"], 0.0);
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "ping");
        assert!(
            user_agent.starts_with("FlashHub/"),
            "User-Agent 必须诚实声明自身身份，实际为 {user_agent:?}"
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
