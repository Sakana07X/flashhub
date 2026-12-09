//! 模型目录：多格式智能解析、排序推荐与在线拉取。
//!
//! 面板只需要一个「获取模型」按钮，但要同时吃得下 OpenAI、OpenCode / models.dev、
//! OpenRouter、Ollama 与自定义网关的响应，因此解析层严格按「有显式元数据就用元数据、
//! 没有就按模型 ID 做**保守**推断」的顺序工作：不确定的能力一律留 `None`，绝不瞎猜。

use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

use super::client::is_opencode_host;

/// 单次拉取最多接受的模型条数，避免异常网关一次吐回上万条把内存与面板打满。
const MAX_MODELS: usize = 500;

/// OpenCode Go 的官方统一目录地址，用于 `/zen/go`、`/inference/go` 前缀缺少 `/models` 时回退。
const OPENCODE_GO_MODELS_URL: &str = "https://opencode.ai/inference/go/v1/models";

/// 能力来自服务端显式元数据。
pub const SOURCE_METADATA: &str = "metadata";
/// 能力由模型 ID 保守推断（端点只返回了最小 OpenAI 列表）。
pub const SOURCE_INFERRED: &str = "inferred";

/// OpenCode Go 目录。
pub const PROVIDER_OPENCODE_GO: &str = "opencode-go";
/// OpenCode 主站目录。
pub const PROVIDER_OPENCODE: &str = "opencode";
/// 其余一切 OpenAI 兼容端点。
pub const PROVIDER_OPENAI_COMPATIBLE: &str = "openai-compatible";

/// 单个模型的能力集合。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelCapabilities {
    pub vision: Option<bool>,
    pub tools: Option<bool>,
    pub reasoning: Option<bool>,
    pub structured_output: Option<bool>,
    pub audio: Option<bool>,
    pub video: Option<bool>,
    pub pdf: Option<bool>,
    pub temperature: Option<bool>,
    /// 归一化后的输入模态家族（`text` / `image` / `audio` / `video` / `pdf`）。
    pub input_modalities: Vec<String>,
    /// `metadata`（服务端显式元数据）或 `inferred`（按模型 ID 推断）。
    pub source: &'static str,
}

impl Default for ModelCapabilities {
    fn default() -> Self {
        Self {
            vision: None,
            tools: None,
            reasoning: None,
            structured_output: None,
            audio: None,
            video: None,
            pdf: None,
            temperature: None,
            input_modalities: Vec::new(),
            source: SOURCE_INFERRED,
        }
    }
}

/// 目录里的单个模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub owned_by: Option<String>,
    /// `chat` / `embedding` / `decision` / `image` / `audio` / `other`。
    pub kind: String,
    pub description: Option<String>,
    pub context_limit: Option<u64>,
    pub output_limit: Option<u64>,
    pub featured: bool,
    pub zdr: Option<bool>,
    pub capabilities: ModelCapabilities,
}

/// 面板可直接采纳的推荐模型。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ModelRecommendations {
    pub text_model: Option<String>,
    pub vision_model: Option<String>,
}

/// 一次拉取的完整结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ModelListResult {
    pub source_url: String,
    pub provider: &'static str,
    pub opencode_compat: bool,
    pub total: usize,
    pub recommended: ModelRecommendations,
    pub models: Vec<ModelInfo>,
}

/// 取出模型数组：兼容 `{"data": [...]}`、`{"models": [...]}` 与顶层数组三种形态。
fn model_array(raw: &Value) -> &[Value] {
    let found = raw
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| raw.get("models").and_then(Value::as_array))
        .or_else(|| raw.as_array());
    found.map_or(&[], Vec::as_slice)
}

fn nested<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

fn nested_u64(value: &Value, path: &[&str]) -> Option<u64> {
    match nested(value, path)? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 能力开关既可能是裸 bool，也可能是 `{"supported": true}` 形态。
fn capability_flag(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(flag) => Some(*flag),
        other => other.get("supported").and_then(Value::as_bool),
    }
}

/// 归一化输入模态：`image` 与 `image/*` 同族，`audio*` / `video*` / 含 `pdf` 各自成族。
fn modality_family(normalized: &str) -> Option<&'static str> {
    if normalized.starts_with("image") {
        Some("image")
    } else if normalized.starts_with("audio") {
        Some("audio")
    } else if normalized.starts_with("video") {
        Some("video")
    } else if normalized.contains("pdf") {
        Some("pdf")
    } else if normalized.starts_with("text") {
        Some("text")
    } else {
        None
    }
}

/// 显式 `type` 字段到内部 `kind` 的映射；无法识别时按 `other` 处理。
fn kind_from_type(raw: &str) -> Option<&'static str> {
    let value = raw.trim().to_ascii_lowercase();
    Some(match value.as_str() {
        "" => return None,
        "chat" | "language" | "text" | "llm" | "completion" => "chat",
        "embedding" | "embeddings" => "embedding",
        "decision" => "decision",
        "image" | "image_generation" | "image-generation" => "image",
        "audio" | "speech" | "transcription" => "audio",
        _ => "other",
    })
}

/// 无 `type` 时按模型 ID 判断类别（embedding 必须先判，否则 `text-embedding-3` 会被当 chat）。
fn infer_kind(id: &str) -> &'static str {
    let lower = id.to_ascii_lowercase();
    if ["embed", "bge", "rerank"]
        .iter()
        .any(|hint| lower.contains(hint))
    {
        return "embedding";
    }
    if ["dall-e", "stable-diffusion", "flux", "seedream"]
        .iter()
        .any(|hint| lower.contains(hint))
    {
        return "image";
    }
    if ["whisper", "tts", "speech"]
        .iter()
        .any(|hint| lower.contains(hint))
    {
        return "audio";
    }
    "chat"
}

/// 解析服务端给出的显式能力元数据；返回 `(能力, 是否真的读到过元数据)`。
fn capabilities_from_entry(entry: &Value) -> (ModelCapabilities, bool) {
    let mut caps = ModelCapabilities {
        source: SOURCE_METADATA,
        ..ModelCapabilities::default()
    };
    let mut found = false;

    // 1) 输入模态：OpenCode / models.dev 的 modalities.input、OpenRouter 的 architecture.input_modalities
    let modalities = nested(entry, &["modalities", "input"])
        .and_then(Value::as_array)
        .or_else(|| nested(entry, &["architecture", "input_modalities"]).and_then(Value::as_array));
    if let Some(list) = modalities {
        let mut inputs: Vec<String> = Vec::new();
        for item in list {
            let Some(text) = item.as_str() else {
                continue;
            };
            let normalized = text.trim().to_ascii_lowercase();
            if normalized.is_empty() {
                continue;
            }
            let Some(family) = modality_family(&normalized) else {
                continue;
            };
            match family {
                "image" => caps.vision = Some(true),
                "audio" => caps.audio = Some(true),
                "video" => caps.video = Some(true),
                "pdf" => caps.pdf = Some(true),
                _ => {}
            }
            if !inputs.iter().any(|existing| existing == family) {
                inputs.push(family.to_string());
            }
        }
        if !inputs.is_empty() {
            found = true;
            // 有显式输入模态列表时，「列表里没有」就是确定的「不支持」，与 vision 一致。
            if caps.vision.is_none() {
                caps.vision = Some(false);
            }
            if caps.audio.is_none() {
                caps.audio = Some(false);
            }
            if caps.video.is_none() {
                caps.video = Some(false);
            }
            if caps.pdf.is_none() {
                caps.pdf = Some(false);
            }
            caps.input_modalities = inputs;
        }
    }

    // 2) OpenCode / models.dev 的能力对象（`{"supported": bool}` 与裸 bool 两种写法都吃）
    let capability_object = entry.get("capabilities");
    if let Some(flag) = capability_flag(capability_object.and_then(|caps| caps.get("tools"))) {
        caps.tools = Some(flag);
        found = true;
    }
    if let Some(flag) = capability_flag(capability_object.and_then(|caps| caps.get("reasoning"))) {
        caps.reasoning = Some(flag);
        found = true;
    }
    if let Some(flag) =
        capability_flag(capability_object.and_then(|caps| caps.get("structured_output")))
    {
        caps.structured_output = Some(flag);
        found = true;
    }
    if let Some(flag) = capability_flag(capability_object.and_then(|caps| caps.get("temperature")))
    {
        caps.temperature = Some(flag);
        found = true;
    }
    if let Some(flag) = capability_flag(capability_object.and_then(|caps| caps.get("vision"))) {
        caps.vision = Some(flag);
        found = true;
    }
    if let Some(flag) = capability_flag(capability_object.and_then(|caps| caps.get("audio"))) {
        caps.audio = Some(flag);
        found = true;
    }
    if let Some(flag) = capability_flag(capability_object.and_then(|caps| caps.get("video"))) {
        caps.video = Some(flag);
        found = true;
    }
    if let Some(flag) = capability_flag(capability_object.and_then(|caps| caps.get("pdf"))) {
        caps.pdf = Some(flag);
        found = true;
    }

    // 3) OpenRouter 的 supported_parameters（列表本身即权威：缺项就是不支持）
    if let Some(params) = entry.get("supported_parameters").and_then(Value::as_array)
        && !params.is_empty()
    {
        let mut tools = false;
        let mut reasoning = false;
        let mut structured = false;
        for param in params {
            let Some(text) = param.as_str() else {
                continue;
            };
            match text.trim().to_ascii_lowercase().as_str() {
                "tools" | "tool_choice" => tools = true,
                "reasoning" | "include_reasoning" | "reasoning_effort" => reasoning = true,
                "structured_outputs" | "response_format" => structured = true,
                _ => {}
            }
        }
        caps.tools = Some(tools);
        caps.reasoning = Some(reasoning);
        caps.structured_output = Some(structured);
        found = true;
    }

    (caps, found)
}

/// 最小 OpenAI 列表下的保守推断：只给「一看就知道」的能力下定论，其余留 `None`。
///
/// 函数内的模型家族关键字只用于「端点只返回模型 ID」时判断是否支持读图/推理，
/// 不表达任何供应商偏好；认不出来就保持 `None`，绝不瞎猜。
fn infer_capabilities(id: &str) -> ModelCapabilities {
    let lower = id.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();

    let vision = [
        "gpt-4o", "gpt-5", "claude-3", "claude-4", "claude-5", "gemini", "vision",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
        || tokens.contains(&"vl");
    let reasoning = ["reasoner", "qwq", "thinking"]
        .iter()
        .any(|hint| lower.contains(hint))
        || ["r1", "o1", "o3", "o4"]
            .iter()
            .any(|token| tokens.contains(token));

    ModelCapabilities {
        vision: vision.then_some(true),
        reasoning: reasoning.then_some(true),
        source: SOURCE_INFERRED,
        ..ModelCapabilities::default()
    }
}

fn parse_entry(entry: &Value) -> Option<ModelInfo> {
    let id = entry
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let (capabilities, has_metadata) = capabilities_from_entry(entry);
    let capabilities = if has_metadata {
        capabilities
    } else {
        infer_capabilities(&id)
    };

    let kind = entry
        .get("type")
        .and_then(Value::as_str)
        .and_then(kind_from_type)
        .unwrap_or_else(|| infer_kind(&id))
        .to_string();

    let context_limit =
        nested_u64(entry, &["limit", "context"]).or_else(|| nested_u64(entry, &["context_length"]));
    let output_limit = nested_u64(entry, &["limit", "output"])
        .or_else(|| nested_u64(entry, &["top_provider", "max_completion_tokens"]));

    let featured = nested(entry, &["go", "featured"])
        .and_then(Value::as_bool)
        .or_else(|| entry.get("featured").and_then(Value::as_bool))
        .unwrap_or(false);
    let zdr = nested(entry, &["go", "zdr"]).and_then(Value::as_bool);

    Some(ModelInfo {
        name: string_field(entry, "name").unwrap_or_else(|| id.clone()),
        id,
        owned_by: string_field(entry, "owned_by"),
        kind,
        description: string_field(entry, "description"),
        context_limit,
        output_limit,
        featured,
        zdr,
        capabilities,
    })
}

/// 目录排序：`chat` 优先 → `featured` 优先 → `id` 字母序。
fn sort_models(models: &mut [ModelInfo]) {
    models.sort_by(|a, b| {
        let a_chat = a.kind == "chat";
        let b_chat = b.kind == "chat";
        b_chat
            .cmp(&a_chat)
            .then_with(|| b.featured.cmp(&a.featured))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// 把任意 `/models` 响应解析成排好序的模型列表（按 id 去重，最多 `MAX_MODELS` 条）。
pub fn parse_models_payload(raw: &Value) -> Vec<ModelInfo> {
    let mut models: Vec<ModelInfo> = Vec::new();
    for entry in model_array(raw) {
        let Some(info) = parse_entry(entry) else {
            continue;
        };
        if models.iter().any(|existing| existing.id == info.id) {
            continue;
        }
        if models.len() >= MAX_MODELS {
            break;
        }
        models.push(info);
    }
    sort_models(&mut models);
    models
}

/// 轻量快模型关键字：优先推荐这类模型做默认文本模型。
fn looks_light(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    ["flash", "mini", "chat", "haiku"]
        .iter()
        .any(|hint| lower.contains(hint))
}

fn pick_text_model(chats: &[&ModelInfo]) -> Option<String> {
    let light_featured = chats
        .iter()
        .find(|model| model.featured && looks_light(&model.id));
    let featured = chats.iter().find(|model| model.featured);
    light_featured
        .or(featured)
        .or_else(|| chats.first())
        .map(|model| model.id.clone())
}

fn pick_vision_model(chats: &[&ModelInfo]) -> Option<String> {
    let vision: Vec<&&ModelInfo> = chats
        .iter()
        .filter(|model| model.capabilities.vision == Some(true))
        .collect();
    vision
        .iter()
        .find(|model| model.featured && looks_light(&model.id))
        .or_else(|| vision.iter().find(|model| model.featured))
        .or_else(|| vision.first())
        .map(|model| model.id.clone())
}

/// 推荐默认文本模型与视觉模型；只从 `kind == "chat"` 里挑，embedding / rerank 永不入选。
pub fn recommend_models(models: &[ModelInfo]) -> ModelRecommendations {
    let chats: Vec<&ModelInfo> = models.iter().filter(|m| m.kind == "chat").collect();
    ModelRecommendations {
        text_model: pick_text_model(&chats),
        vision_model: pick_vision_model(&chats),
    }
}

/// 判定提供方标识：OpenCode 主站 / OpenCode Go / 其余 OpenAI 兼容端点。
fn provider_for(base_url: &str) -> &'static str {
    if !is_opencode_host(base_url) {
        return PROVIDER_OPENAI_COMPATIBLE;
    }
    let path = reqwest::Url::parse(base_url.trim())
        .map(|url| url.path().to_ascii_lowercase())
        .unwrap_or_default();
    if path.split('/').any(|segment| segment == "go") {
        PROVIDER_OPENCODE_GO
    } else {
        PROVIDER_OPENCODE
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

async fn get_models(
    http: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
) -> anyhow::Result<reqwest::Response> {
    let mut request = http.get(url);
    if let Some(key) = api_key.map(str::trim).filter(|key| !key.is_empty()) {
        request = request.bearer_auth(key);
    }
    Ok(request.send().await?)
}

/// 在线拉取模型目录：`{base_url}/models`，OpenCode Go 前缀 404 时回退官方目录。
///
/// `api_key` 允许为 `None`，以支持无需鉴权的公开目录与本地 Ollama。
pub async fn fetch_models(
    base_url: &str,
    api_key: Option<&str>,
    timeout: Duration,
) -> anyhow::Result<ModelListResult> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        anyhow::bail!("模型地址不能为空");
    }

    let http = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10))
        .user_agent(format!("FlashHub/{}", crate::VERSION))
        .build()?;

    let provider = provider_for(trimmed);
    let mut source_url = format!("{trimmed}/models");
    let mut response = get_models(&http, &source_url, api_key).await?;

    // OpenCode Go 的 /zen/go、/inference/go 前缀不保证挂 /models，官方建议回到统一目录。
    if response.status() == reqwest::StatusCode::NOT_FOUND
        && provider == PROVIDER_OPENCODE_GO
        && source_url != OPENCODE_GO_MODELS_URL
    {
        source_url = OPENCODE_GO_MODELS_URL.to_string();
        response = get_models(&http, &source_url, api_key).await?;
    }

    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        anyhow::bail!("模型目录返回 {}: {}", status, clip(&body, 200));
    }
    let payload: Value = serde_json::from_str(&body)
        .map_err(|e| anyhow::anyhow!("模型目录响应不是合法 JSON: {e}"))?;

    let models = parse_models_payload(&payload);
    if models.is_empty() {
        anyhow::bail!("模型目录为空或格式无法识别");
    }
    let recommended = recommend_models(&models);

    Ok(ModelListResult {
        source_url,
        provider,
        opencode_compat: is_opencode_host(trimmed),
        total: models.len(),
        recommended,
        models,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// OpenCode Go 真实形态片段：models.dev 元数据 + go 推荐位。
    fn opencode_go_payload() -> Value {
        json!({
            "object": "list",
            "data": [
                {
                    "id": "vendor-k3",
                    "type": "chat",
                    "name": "Vendor K3",
                    "description": "长上下文对话模型",
                    "modalities": { "input": ["text", "image"], "output": ["text"] },
                    "capabilities": {
                        "tools": { "supported": true },
                        "reasoning": { "supported": true },
                        "structured_output": { "supported": true },
                        "temperature": { "supported": false }
                    },
                    "limit": { "context": 262144, "output": 32768 },
                    "go": { "featured": false, "zdr": true }
                },
                {
                    "id": "vendor-v4.1-flash",
                    "type": "chat",
                    "name": "Vendor V4.1 Flash",
                    "description": "轻量快模型",
                    "modalities": { "input": ["text", "image/png", "audio/wav", "video/mp4", "application/pdf"] },
                    "capabilities": {
                        "tools": true,
                        "reasoning": true,
                        "structured_output": true,
                        "temperature": true
                    },
                    "limit": { "context": 1000000, "output": 65536 },
                    "go": { "featured": true, "zdr": false }
                },
                {
                    "id": "text-embedding-4",
                    "type": "embedding",
                    "name": "Embedding 4",
                    "limit": { "context": 8192 }
                }
            ]
        })
    }

    #[test]
    fn parses_opencode_go_metadata_into_capabilities_limits_and_ranking() {
        let models = parse_models_payload(&opencode_go_payload());
        assert_eq!(models.len(), 3);

        // chat + featured 排在最前，embedding 落到最后
        assert_eq!(models[0].id, "vendor-v4.1-flash");
        assert!(models[0].featured);
        assert_eq!(models[0].zdr, Some(false));
        assert!(models[2].kind == "embedding");

        let flash = &models[0];
        assert_eq!(flash.kind, "chat");
        assert_eq!(flash.name, "Vendor V4.1 Flash");
        assert_eq!(flash.description.as_deref(), Some("轻量快模型"));
        assert_eq!(flash.context_limit, Some(1_000_000));
        assert_eq!(flash.output_limit, Some(65_536));
        assert_eq!(flash.capabilities.source, SOURCE_METADATA);
        assert_eq!(flash.capabilities.vision, Some(true));
        assert_eq!(flash.capabilities.tools, Some(true));
        assert_eq!(flash.capabilities.reasoning, Some(true));
        assert_eq!(flash.capabilities.structured_output, Some(true));
        assert_eq!(flash.capabilities.temperature, Some(true));
        assert_eq!(flash.capabilities.audio, Some(true));
        assert_eq!(flash.capabilities.video, Some(true));
        assert_eq!(flash.capabilities.pdf, Some(true));
        assert_eq!(
            flash.capabilities.input_modalities,
            vec![
                "text".to_string(),
                "image".to_string(),
                "audio".to_string(),
                "video".to_string(),
                "pdf".to_string()
            ]
        );

        // 不支持自定义温度的模型必须原样透出 false，面板据此隐藏温度控件
        let k3 = models
            .iter()
            .find(|m| m.id == "vendor-k3")
            .expect("vendor-k3 应被解析");
        assert_eq!(k3.capabilities.temperature, Some(false));
        assert_eq!(k3.capabilities.tools, Some(true));
        assert_eq!(k3.zdr, Some(true));
        assert_eq!(k3.context_limit, Some(262_144));

        let recommended = recommend_models(&models);
        assert_eq!(recommended.text_model.as_deref(), Some("vendor-v4.1-flash"));
        assert_eq!(
            recommended.vision_model.as_deref(),
            Some("vendor-v4.1-flash")
        );
    }

    #[test]
    fn parses_openrouter_metadata_from_architecture_and_supported_parameters() {
        let payload = json!({
            "data": [
                {
                    "id": "vendor/vision-pro",
                    "name": "Vision Pro",
                    "architecture": { "input_modalities": ["text", "image"] },
                    "supported_parameters": ["temperature", "tools", "response_format"],
                    "context_length": 200000,
                    "top_provider": { "max_completion_tokens": 8192 },
                    "created": 1
                }
            ]
        });
        let models = parse_models_payload(&payload);
        assert_eq!(models.len(), 1);
        let model = &models[0];
        assert_eq!(model.kind, "chat");
        assert_eq!(model.capabilities.source, SOURCE_METADATA);
        assert_eq!(model.capabilities.vision, Some(true));
        assert_eq!(model.capabilities.tools, Some(true));
        // 列表是权威的：没列 reasoning 就是明确不支持
        assert_eq!(model.capabilities.reasoning, Some(false));
        assert_eq!(model.capabilities.structured_output, Some(true));
        assert_eq!(model.context_limit, Some(200_000));
        assert_eq!(model.output_limit, Some(8192));
        assert!(!model.featured);
    }

    #[test]
    fn minimal_openai_list_falls_back_to_conservative_inference() {
        let payload = json!({
            "object": "list",
            "data": [
                { "id": "text-embedding-3-small", "object": "model", "owned_by": "system" },
                { "id": "gpt-4o-mini", "object": "model", "owned_by": "system" },
                { "id": "some-plain-chat", "object": "model", "owned_by": "system" },
                { "id": "qwen2.5-vl-72b", "object": "model", "owned_by": "system" },
                { "id": "vendor-reasoner-distill", "object": "model", "owned_by": "system" }
            ]
        });
        let models = parse_models_payload(&payload);

        // embedding 一律排到最后，且不参与推荐
        assert_eq!(
            models.last().map(|m| m.id.as_str()),
            Some("text-embedding-3-small")
        );
        assert_eq!(models.last().map(|m| m.kind.as_str()), Some("embedding"));
        assert_eq!(
            models.last().map(|m| m.capabilities.source),
            Some(SOURCE_INFERRED)
        );

        let chat = |id: &str| {
            models
                .iter()
                .find(|m| m.id == id)
                .unwrap_or_else(|| panic!("{id} 应被解析"))
        };
        assert_eq!(chat("gpt-4o-mini").capabilities.vision, Some(true));
        assert_eq!(chat("qwen2.5-vl-72b").capabilities.vision, Some(true));
        assert_eq!(
            chat("vendor-reasoner-distill").capabilities.reasoning,
            Some(true)
        );

        // 看不出来的能力绝不瞎猜，全部保持 None
        let plain = chat("some-plain-chat");
        assert_eq!(plain.capabilities.vision, None);
        assert_eq!(plain.capabilities.tools, None);
        assert_eq!(plain.capabilities.reasoning, None);
        assert_eq!(plain.capabilities.structured_output, None);
        assert_eq!(plain.capabilities.temperature, None);
        assert!(plain.capabilities.input_modalities.is_empty());

        let recommended = recommend_models(&models);
        // 没有 featured 标记时按 id 字母序落到第一个 chat，embedding 永不入选
        let first_chat = models
            .iter()
            .find(|m| m.kind == "chat")
            .map(|m| m.id.clone());
        assert_eq!(recommended.text_model, first_chat);
        assert_eq!(recommended.vision_model.as_deref(), Some("gpt-4o-mini"));
    }

    #[test]
    fn accepts_data_models_and_top_level_array_shapes_with_dedup_and_cap() {
        let data_shape = json!({ "data": [{ "id": "a-chat" }, { "id": "a-chat" }] });
        let models = parse_models_payload(&data_shape);
        assert_eq!(models.len(), 1, "同一 id 必须去重");

        let ollama_shape = json!({ "models": [{ "id": "llama3:8b", "name": "llama3:8b" }] });
        let models = parse_models_payload(&ollama_shape);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].kind, "chat");

        let array_shape = json!([{ "id": "b-chat" }]);
        assert_eq!(parse_models_payload(&array_shape).len(), 1);

        // 空数组、缺 id、非对象元素一律跳过，绝不 panic
        assert!(parse_models_payload(&json!({ "data": [] })).is_empty());
        assert!(parse_models_payload(&json!({ "data": [{ "name": "无 id" }] })).is_empty());
        assert!(parse_models_payload(&json!({ "data": ["字符串"] })).is_empty());
        assert!(parse_models_payload(&json!(null)).is_empty());

        // 超量目录被截断
        let many: Vec<Value> = (0..MAX_MODELS + 25)
            .map(|i| json!({ "id": format!("bulk-{i:04}") }))
            .collect();
        assert_eq!(
            parse_models_payload(&json!({ "data": many })).len(),
            MAX_MODELS
        );
    }

    #[test]
    fn recommendations_never_pick_embedding_and_prefer_light_featured_chats() {
        let payload = json!({
            "data": [
                { "id": "bge-large-zh", "type": "embedding" },
                { "id": "vision-embedding", "type": "embedding", "capabilities": { "vision": true } },
                { "id": "heavy-chat-pro", "type": "chat" },
                { "id": "light-mini-chat", "type": "chat", "go": { "featured": true } }
            ]
        });
        let models = parse_models_payload(&payload);
        let recommended = recommend_models(&models);
        assert_eq!(recommended.text_model.as_deref(), Some("light-mini-chat"));
        // 没有任何 chat 模型声明视觉能力时，视觉推荐必须为空而不是硬塞 embedding
        assert_eq!(recommended.vision_model, None);

        // 只有非 chat 模型时两个推荐都为空
        let only_embedding =
            parse_models_payload(&json!({ "data": [{ "id": "nomic-embed-text" }] }));
        assert_eq!(only_embedding[0].kind, "embedding");
        assert_eq!(
            recommend_models(&only_embedding),
            ModelRecommendations::default()
        );
    }

    #[test]
    fn provider_detection_distinguishes_opencode_go_from_plain_endpoints() {
        assert_eq!(
            provider_for("https://opencode.ai/zen/go/v1"),
            PROVIDER_OPENCODE_GO
        );
        assert_eq!(
            provider_for("https://opencode.ai/inference/go/v1"),
            PROVIDER_OPENCODE_GO
        );
        assert_eq!(provider_for("https://opencode.ai/v1"), PROVIDER_OPENCODE);
        assert_eq!(
            provider_for("https://api.hub.example/v1"),
            PROVIDER_OPENAI_COMPATIBLE
        );
        assert_eq!(
            provider_for("http://127.0.0.1:11434/v1"),
            PROVIDER_OPENAI_COMPATIBLE
        );
    }
}
