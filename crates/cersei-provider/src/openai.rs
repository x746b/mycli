//! OpenAI-compatible provider (works with OpenAI, Azure, Ollama, oMLX, etc.)

use crate::*;
use cersei_types::*;
use futures::StreamExt;
use std::collections::HashMap;
use tokio::sync::mpsc;

const OPENAI_API_BASE: &str = "https://api.openai.com/v1";

pub struct OpenAi {
    auth: Auth,
    base_url: String,
    default_model: String,
    reasoning_levels: Option<Vec<String>>,
    client: reqwest::Client,
}

impl OpenAi {
    pub fn new(auth: Auth) -> Self {
        Self {
            auth,
            base_url: OPENAI_API_BASE.to_string(),
            default_model: "gpt-4o".to_string(),
            reasoning_levels: None,
            client: reqwest::Client::new(),
        }
    }

    pub fn from_env() -> Result<Self> {
        let key = std::env::var("OPENAI_API_KEY")
            .map_err(|_| CerseiError::Auth("OPENAI_API_KEY not set".into()))?;
        Ok(Self::new(Auth::ApiKey(key)))
    }

    pub fn builder() -> OpenAiBuilder {
        OpenAiBuilder::default()
    }
}

/// Tracks in-progress tool calls being streamed from the API.
struct ToolCallAccumulator {
    /// tool call index → (id, function name, accumulated arguments)
    calls: HashMap<u32, (String, String, String)>,
    /// Set of tool call indices for which we have already emitted ContentBlockStart
    started: std::collections::HashSet<u32>,
}

impl ToolCallAccumulator {
    fn new() -> Self {
        Self {
            calls: HashMap::new(),
            started: std::collections::HashSet::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }
}

/// Convert cersei Message history into OpenAI API messages, preserving tool
/// use / tool result round-trip structure.
pub(crate) fn convert_messages(messages: &[Message]) -> Vec<serde_json::Value> {
    let mut api_messages: Vec<serde_json::Value> = Vec::new();

    for msg in messages {
        match msg.role {
            Role::User => {
                // Check if this is a user message carrying tool results
                if let MessageContent::Blocks(blocks) = &msg.content {
                    let mut tool_results: Vec<serde_json::Value> = Vec::new();
                    let mut text_parts: Vec<String> = Vec::new();

                    for block in blocks {
                        match block {
                            ContentBlock::ToolResult {
                                tool_use_id,
                                content,
                                is_error,
                            } => {
                                let content_str = match content {
                                    ToolResultContent::Text(t) => t.clone(),
                                    ToolResultContent::Blocks(bs) => bs
                                        .iter()
                                        .filter_map(|b| {
                                            if let ContentBlock::Text { text } = b {
                                                Some(text.as_str())
                                            } else {
                                                None
                                            }
                                        })
                                        .collect::<Vec<_>>()
                                        .join(""),
                                };
                                // Prepend error marker if flagged
                                let final_content = if is_error.unwrap_or(false) {
                                    format!("Error: {}", content_str)
                                } else {
                                    content_str
                                };
                                tool_results.push(serde_json::json!({
                                    "role": "tool",
                                    "tool_call_id": tool_use_id,
                                    "content": final_content,
                                }));
                            }
                            ContentBlock::Text { text } => {
                                text_parts.push(text.clone());
                            }
                            _ => {}
                        }
                    }

                    // Emit tool results as separate "tool" role messages
                    for tr in tool_results {
                        api_messages.push(tr);
                    }
                    // Emit any remaining text as a user message
                    if !text_parts.is_empty() {
                        api_messages.push(serde_json::json!({
                            "role": "user",
                            "content": text_parts.join(""),
                        }));
                    }
                } else {
                    api_messages.push(serde_json::json!({
                        "role": "user",
                        "content": msg.get_all_text(),
                    }));
                }
            }
            Role::Assistant => {
                // Check for tool use blocks
                if let MessageContent::Blocks(blocks) = &msg.content {
                    let mut text_parts: Vec<String> = Vec::new();
                    let mut tool_calls: Vec<serde_json::Value> = Vec::new();
                    let mut thinking_parts: Vec<String> = Vec::new();

                    for block in blocks {
                        match block {
                            ContentBlock::Text { text } => {
                                text_parts.push(text.clone());
                            }
                            ContentBlock::ToolUse { id, name, input } => {
                                tool_calls.push(serde_json::json!({
                                    "id": id,
                                    "type": "function",
                                    "function": {
                                        "name": name,
                                        "arguments": input.to_string(),
                                    }
                                }));
                            }
                            ContentBlock::Thinking { thinking, .. } => {
                                thinking_parts.push(thinking.clone());
                            }
                            _ => {}
                        }
                    }

                    let mut assistant_msg = serde_json::json!({
                        "role": "assistant",
                    });
                    let combined_text = text_parts.join("");
                    if !combined_text.is_empty() {
                        assistant_msg["content"] = serde_json::json!(combined_text);
                    }
                    if !tool_calls.is_empty() {
                        assistant_msg["tool_calls"] =
                            serde_json::Value::Array(tool_calls);
                    }
                    // Kimi/DeepSeek thinking mode: echo reasoning_content back
                    let combined_thinking = thinking_parts.join("");
                    if !combined_thinking.is_empty() {
                        assistant_msg["reasoning_content"] =
                            serde_json::json!(combined_thinking);
                    }
                    // Ensure at least content is present (some APIs require it)
                    if assistant_msg.get("content").is_none()
                        && assistant_msg.get("tool_calls").is_none()
                    {
                        assistant_msg["content"] = serde_json::json!("");
                    }
                    api_messages.push(assistant_msg);
                } else {
                    api_messages.push(serde_json::json!({
                        "role": "assistant",
                        "content": msg.get_all_text(),
                    }));
                }
            }
            Role::System => {
                api_messages.push(serde_json::json!({
                    "role": "system",
                    "content": msg.get_all_text(),
                }));
            }
        }
    }

    api_messages
}

/// The GPT-5 family and the o-series reasoning models dropped `max_tokens` in
/// favour of `max_completion_tokens`, and only accept the default sampling
/// temperature. Every other OpenAI-compatible backend we talk to (oMLX, Ollama,
/// DeepSeek, Moonshot, Gemini-compat) still expects `max_tokens`, so this is
/// gated on the model name rather than applied everywhere.
fn is_restricted_openai_model(model: &str) -> bool {
    // Routers and proxies prefix names like "openai/gpt-5.4"; keep the last segment.
    let name = model
        .rsplit(['/', ':'])
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();

    name.starts_with("gpt-5")
        || name.starts_with("o1")
        || name.starts_with("o3")
        || name.starts_with("o4")
}

#[async_trait::async_trait]
impl Provider for OpenAi {
    fn name(&self) -> &str {
        "openai"
    }

    fn context_window(&self, model: &str) -> u64 {
        match model {
            m if m.contains("gpt-4o") => 128_000,
            m if m.contains("gpt-4-turbo") => 128_000,
            m if m.contains("gpt-4") => 8_192,
            m if m.contains("gpt-3.5") => 16_385,
            _ => 128_000,
        }
    }

    fn capabilities(&self, _model: &str) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: true,
            tool_use: true,
            vision: true,
            thinking: false,
            system_prompt: true,
            caching: false,
        }
    }

    async fn complete(&self, request: CompletionRequest) -> Result<CompletionStream> {
        let model = if request.model.is_empty() {
            self.default_model.clone()
        } else {
            request.model.clone()
        };

        let effort = request.options.get::<String>("reasoning_effort");
        if let Some(effort) = &effort {
            let levels = if model == self.default_model {
                self.reasoning_levels.as_deref()
            } else {
                None
            };
            crate::reasoning::validate_with_levels(&model, effort, levels)?;
        }
        // Explicit effort must never be silently downgraded to keep tools
        // working. Responses supports both, preserving encrypted reasoning.
        // An omitted effort also uses Responses, so "default" means the
        // model's actual default rather than silently disabling reasoning.
        if crate::reasoning::uses_responses(&model) {
            let auth = match &self.auth {
                Auth::ApiKey(key) | Auth::Bearer(key) => format!("Bearer {key}"),
                Auth::OAuth { token, .. } => format!("Bearer {}", token.access_token),
                Auth::Custom(_) => String::new(),
            };
            return crate::responses::complete(&self.client,
                &format!("{}/responses", self.base_url.trim_end_matches('/')),
                &auth, crate::responses::body(&request, &model));
        }

        // Build OpenAI-format messages with proper tool use round-trips
        let mut api_messages: Vec<serde_json::Value> = Vec::new();

        if let Some(system) = &request.system {
            api_messages.push(serde_json::json!({
                "role": "system",
                "content": system,
            }));
        }

        api_messages.extend(convert_messages(&request.messages));

        let restricted = is_restricted_openai_model(&model);
        let token_param = if restricted {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };

        let mut body = serde_json::json!({
            "model": model,
            "messages": api_messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        body[token_param] = serde_json::json!(request.max_tokens);

        // Restricted models reject any explicit temperature, including from
        // effort levels and the compaction pass.
        if let Some(temp) = request.temperature {
            if !restricted {
                body["temperature"] = serde_json::json!(temp);
            }
        }

        if let Some(effort) = &effort {
            crate::reasoning::apply_chat(&mut body, &model, effort);
        }
        apply_generation_options(&mut body, &request.options, restricted)?;

        if !request.tools.is_empty() {
            let tools: Vec<serde_json::Value> = request
                .tools
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.input_schema,
                        }
                    })
                })
                .collect();
            body["tools"] = serde_json::Value::Array(tools);
        }

        let url = format!("{}/chat/completions", self.base_url);
        let auth_header = match &self.auth {
            Auth::ApiKey(key) | Auth::Bearer(key) => format!("Bearer {}", key),
            Auth::OAuth { token, .. } => format!("Bearer {}", token.access_token),
            Auth::Custom(_) => String::new(),
        };

        let (tx, rx) = mpsc::channel(256);

        let req = self
            .client
            .post(&url)
            .header("authorization", &auth_header)
            .header("content-type", "application/json")
            .json(&body)
            .build()
            .map_err(CerseiError::Http)?;

        let client = self.client.clone();

        tokio::spawn(async move {
            let work = async {
            match client.execute(req).await {
                Ok(response) => {
                    if !response.status().is_success() {
                        let status = response.status().as_u16();
                        let body = response.text().await.unwrap_or_default();
                        let _ = tx
                            .send(StreamEvent::Error {
                                message: format!("HTTP {}: {}", status, body),
                            })
                            .await;
                        return;
                    }

                    let _ = tx
                        .send(StreamEvent::MessageStart {
                            id: String::new(),
                            model: String::new(),
                        })
                        .await;

                    let mut stream = response.bytes_stream();
                    let mut buffer = String::new();
                    // Content block tracking
                    let mut text_block_started = false;
                    let mut text_block_index: usize = 0;
                    let mut thinking_block_started = false;
                    let mut thinking_block_closed = false;
                    let mut thinking_block_index: usize = 0;
                    let mut next_block_index: usize = 0;
                    // Track streamed tool calls
                    let mut tool_acc = ToolCallAccumulator::new();
                    let mut tc_index_map: HashMap<u32, usize> = HashMap::new();
                    let mut final_stop_reason: Option<StopReason> = None;
                    let mut stream_usage: Option<Usage> = None;

                    while let Some(chunk) = stream.next().await {
                        match chunk {
                            Ok(bytes) => {
                                buffer.push_str(&String::from_utf8_lossy(&bytes));
                                while let Some(pos) = buffer.find('\n') {
                                    let line = buffer[..pos].to_string();
                                    buffer = buffer[pos + 1..].to_string();

                                    let data = match line.strip_prefix("data: ") {
                                        Some(d) => d.trim(),
                                        None => continue,
                                    };

                                    if data == "[DONE]" {
                                        // Close any open thinking block
                                        if thinking_block_started && !thinking_block_closed {
                                            let _ = tx
                                                .send(StreamEvent::ContentBlockStop {
                                                    index: thinking_block_index,
                                                })
                                                .await;
                                        }
                                        // Close any open text block
                                        if text_block_started {
                                            let _ = tx
                                                .send(StreamEvent::ContentBlockStop {
                                                    index: text_block_index,
                                                })
                                                .await;
                                        }
                                        // Close any open tool call blocks
                                        for (&tc_idx, &block_idx) in &tc_index_map {
                                            if let Some((_, _, ref args)) =
                                                tool_acc.calls.get(&tc_idx)
                                            {
                                                // Flush any remaining arguments
                                                if !args.is_empty() {
                                                    // Already flushed incrementally
                                                }
                                            }
                                            let _ = tx
                                                .send(StreamEvent::ContentBlockStop {
                                                    index: block_idx,
                                                })
                                                .await;
                                        }

                                        let stop_reason = final_stop_reason
                                            .unwrap_or(StopReason::EndTurn);
                                        let _ = tx
                                            .send(StreamEvent::MessageDelta {
                                                stop_reason: Some(stop_reason),
                                                usage: stream_usage.take(),
                                            })
                                            .await;
                                        let _ =
                                            tx.send(StreamEvent::MessageStop).await;
                                        return;
                                    }

                                    let json = match serde_json::from_str::<
                                        serde_json::Value,
                                    >(
                                        data
                                    ) {
                                        Ok(v) => v,
                                        Err(_) => continue,
                                    };

                                    // Servers report a failure after the headers this way.
                                    if let Some(error) = json.get("error").filter(|error| !error.is_null()) {
                                        let message = error["message"].as_str().or(error.as_str())
                                            .map_or_else(|| error.to_string(), String::from);
                                        let _ = tx.send(StreamEvent::Error { message }).await;
                                        return;
                                    }

                                    let choice = &json["choices"][0];

                                    // Track finish_reason
                                    if let Some(fr) = choice["finish_reason"].as_str()
                                    {
                                        final_stop_reason = Some(match fr {
                                            "stop" => StopReason::EndTurn,
                                            "length" => StopReason::MaxTokens,
                                            "tool_calls" => StopReason::ToolUse,
                                            "content_filter" => {
                                                StopReason::ContentFilter
                                            }
                                            _ => StopReason::EndTurn,
                                        });
                                    }

                                    // Track usage if present (some providers include
                                    // it in the stream with stream_options)
                                    if let Some(usage_obj) = json.get("usage") {
                                        if usage_obj.is_object() {
                                            stream_usage = Some(Usage {
                                                input_tokens: usage_obj
                                                    ["prompt_tokens"]
                                                    .as_u64()
                                                    .unwrap_or(0),
                                                output_tokens: usage_obj
                                                    ["completion_tokens"]
                                                    .as_u64()
                                                    .unwrap_or(0),
                                                total_tokens: usage_obj
                                                    ["total_tokens"]
                                                    .as_u64()
                                                    .unwrap_or(0),
                                                cost_usd: None,
                                                // Kept whole: servers report
                                                // cache hits and per-phase
                                                // durations here, and which
                                                // fields exist varies by
                                                // provider.
                                                provider_usage: usage_obj.clone(),
                                            });
                                        }
                                    }

                                    let delta = &choice["delta"];

                                    // Handle reasoning_content (Kimi/DeepSeek thinking)
                                    if let Some(reasoning) = delta["reasoning_content"].as_str() {
                                        if !reasoning.is_empty() {
                                            if !thinking_block_started {
                                                let _ = tx
                                                    .send(
                                                        StreamEvent::ContentBlockStart {
                                                            index: next_block_index,
                                                            block_type: "thinking".into(),
                                                            id: None,
                                                            name: None,
                                                        },
                                                    )
                                                    .await;
                                                thinking_block_index = next_block_index;
                                                next_block_index += 1;
                                                thinking_block_started = true;
                                            }
                                            let _ = tx
                                                .send(StreamEvent::ThinkingDelta {
                                                    index: thinking_block_index,
                                                    thinking: reasoning.to_string(),
                                                })
                                                .await;
                                        }
                                    }

                                    // Handle text content
                                    if let Some(content) = delta["content"].as_str() {
                                        if !content.is_empty() {
                                            // Close thinking block when text starts
                                            if thinking_block_started && !thinking_block_closed {
                                                let _ = tx
                                                    .send(StreamEvent::ContentBlockStop {
                                                        index: thinking_block_index,
                                                    })
                                                    .await;
                                                thinking_block_closed = true;
                                            }
                                            if !text_block_started {
                                                let _ = tx
                                                    .send(
                                                        StreamEvent::ContentBlockStart {
                                                            index: next_block_index,
                                                            block_type: "text".into(),
                                                            id: None,
                                                            name: None,
                                                        },
                                                    )
                                                    .await;
                                                text_block_index = next_block_index;
                                                next_block_index += 1;
                                                text_block_started = true;
                                            }
                                            let _ = tx
                                                .send(StreamEvent::TextDelta {
                                                    index: text_block_index,
                                                    text: content.to_string(),
                                                })
                                                .await;
                                        }
                                    }

                                    // Handle tool calls
                                    if let Some(tool_calls) =
                                        delta["tool_calls"].as_array()
                                    {
                                        // Close thinking/text blocks before first tool call
                                        if tool_acc.is_empty() {
                                            if thinking_block_started && !thinking_block_closed {
                                                let _ = tx
                                                    .send(StreamEvent::ContentBlockStop {
                                                        index: thinking_block_index,
                                                    })
                                                    .await;
                                                thinking_block_closed = true;
                                            }
                                            if text_block_started {
                                                let _ = tx
                                                    .send(StreamEvent::ContentBlockStop {
                                                        index: text_block_index,
                                                    })
                                                    .await;
                                                text_block_started = false;
                                            }
                                        }

                                        for tc in tool_calls {
                                            let tc_idx =
                                                tc["index"].as_u64().unwrap_or(0)
                                                    as u32;

                                            // New tool call? Emit ContentBlockStart
                                            if !tool_acc.started.contains(&tc_idx) {
                                                let id = tc["id"]
                                                    .as_str()
                                                    .unwrap_or("")
                                                    .to_string();
                                                let name = tc["function"]["name"]
                                                    .as_str()
                                                    .unwrap_or("")
                                                    .to_string();

                                                // If no text block was started, tool
                                                // calls start at index 0
                                                if next_block_index == 0 {
                                                    next_block_index = 0;
                                                }
                                                let block_idx = next_block_index;
                                                next_block_index += 1;

                                                tc_index_map
                                                    .insert(tc_idx, block_idx);
                                                tool_acc.calls.insert(
                                                    tc_idx,
                                                    (
                                                        id.clone(),
                                                        name.clone(),
                                                        String::new(),
                                                    ),
                                                );
                                                tool_acc.started.insert(tc_idx);

                                                let _ = tx
                                                    .send(
                                                        StreamEvent::ContentBlockStart {
                                                            index: block_idx,
                                                            block_type: "tool_use"
                                                                .into(),
                                                            id: Some(id),
                                                            name: Some(name),
                                                        },
                                                    )
                                                    .await;
                                            }

                                            // Accumulate arguments and emit deltas
                                            if let Some(args_chunk) =
                                                tc["function"]["arguments"].as_str()
                                            {
                                                if !args_chunk.is_empty() {
                                                    if let Some(entry) =
                                                        tool_acc.calls.get_mut(&tc_idx)
                                                    {
                                                        entry.2.push_str(args_chunk);
                                                    }
                                                    if let Some(&block_idx) =
                                                        tc_index_map.get(&tc_idx)
                                                    {
                                                        let _ = tx
                                                            .send(StreamEvent::InputJsonDelta {
                                                                index: block_idx,
                                                                partial_json:
                                                                    args_chunk
                                                                        .to_string(),
                                                            })
                                                            .await;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                let _ = tx
                                    .send(StreamEvent::Error {
                                        message: e.to_string(),
                                    })
                                    .await;
                                return;
                            }
                        }
                    }

                    // Stream ended without [DONE] — close any open blocks
                    if thinking_block_started && !thinking_block_closed {
                        let _ = tx
                            .send(StreamEvent::ContentBlockStop { index: thinking_block_index })
                            .await;
                    }
                    if text_block_started {
                        let _ = tx
                            .send(StreamEvent::ContentBlockStop { index: text_block_index })
                            .await;
                    }
                    for (_, &block_idx) in &tc_index_map {
                        let _ = tx
                            .send(StreamEvent::ContentBlockStop { index: block_idx })
                            .await;
                    }
                    let stop_reason =
                        final_stop_reason.unwrap_or(StopReason::EndTurn);
                    let _ = tx
                        .send(StreamEvent::MessageDelta {
                            stop_reason: Some(stop_reason),
                            usage: stream_usage.take(),
                        })
                        .await;
                    let _ = tx.send(StreamEvent::MessageStop).await;
                }
                Err(e) => {
                    let _ = tx
                        .send(StreamEvent::Error {
                            message: e.to_string(),
                        })
                        .await;
                }
            }
            };
            // The agent owns the receiver. Dropping it must drop the HTTP
            // request too, even while waiting for headers or a silent stream.
            tokio::select! {
                biased;
                _ = tx.closed() => {},
                _ = work => {},
            }
        });

        Ok(CompletionStream::new(rx))
    }
}

// ─── Builder ─────────────────────────────────────────────────────────────────

fn apply_generation_options(
    body: &mut serde_json::Value,
    options: &ProviderOptions,
    restricted: bool,
) -> Result<()> {
    for key in ["top_p", "min_p"] {
        if let Some(value) = options.get::<f32>(key) {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(CerseiError::Provider(format!("{key} must be between 0 and 1")));
            }
            if !restricted {
                body[key] = serde_json::json!(value);
            }
        }
    }
    // Local template control. Explicit on/off takes precedence over effort's
    // thinking toggle, so /thinking off also works after /reasoning high.
    if let Some(on) = options.get::<bool>("thinking") {
        body["chat_template_kwargs"] = serde_json::json!({ "enable_thinking": on });
        if body.get("thinking").is_some() {
            body["thinking"] = serde_json::json!({ "type": if on { "enabled" } else { "disabled" } });
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct OpenAiBuilder {
    api_key: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    reasoning_levels: Option<Vec<String>>,
    organization: Option<String>,
    project: Option<String>,
}

impl OpenAiBuilder {
    /// Route requests through an explicitly selected OpenAI organization.
    pub fn organization(mut self, organization: impl Into<String>) -> Self {
        self.organization = Some(organization.into());
        self
    }

    /// Route requests through an explicitly selected OpenAI project.
    pub fn project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Override supported efforts for this builder's model only.
    pub fn reasoning_levels(mut self, levels: Vec<String>) -> Self {
        self.reasoning_levels = Some(levels);
        self
    }

    pub fn build(self) -> Result<OpenAi> {
        if let Some(levels) = &self.reasoning_levels {
            crate::reasoning::validate_level_names(levels)?;
        }
        let auth = if let Some(key) = self.api_key {
            Auth::ApiKey(key)
        } else {
            return Err(CerseiError::Auth(
                "No API key provided. Set OPENAI_API_KEY or use .api_key()".into(),
            ));
        };

        let mut headers = reqwest::header::HeaderMap::new();
        for (name, value) in [("openai-organization", self.organization), ("openai-project", self.project)] {
            if let Some(value) = value {
                if value.trim().is_empty() {
                    return Err(CerseiError::Config(format!("{name} must not be empty")));
                }
                let value = reqwest::header::HeaderValue::from_str(&value)
                    .map_err(|_| CerseiError::Config(format!("Invalid {name} header value")))?;
                headers.insert(name, value);
            }
        }
        let client = reqwest::Client::builder().default_headers(headers).build()
            .map_err(|e| CerseiError::Config(format!("Could not build HTTP client: {e}")))?;
        Ok(OpenAi {
            auth,
            base_url: self.base_url.unwrap_or_else(|| OPENAI_API_BASE.to_string()),
            default_model: self.model.unwrap_or_else(|| "gpt-4o".to_string()),
            reasoning_levels: self.reasoning_levels,
            client,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn explicit_project_headers_are_sent_and_do_not_leak_to_another_client() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                loop {
                    let mut bytes = [0; 1024];
                    let count = socket.read(&mut bytes).await.unwrap();
                    assert!(count > 0);
                    request.extend_from_slice(&bytes[..count]);
                    if request.windows(4).any(|w| w == b"\r\n\r\n") { break; }
                }
                requests.push(String::from_utf8(request).unwrap().to_ascii_lowercase());
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
            }
            requests
        });
        let routed = OpenAi::builder().api_key("test").organization("org-test").project("proj-test").build().unwrap();
        let ordinary = OpenAi::builder().api_key("test").build().unwrap();
        for provider in [routed, ordinary] {
            provider.client.get(format!("http://{address}/responses")).send().await.unwrap();
        }
        let requests = server.await.unwrap();
        assert!(requests[0].contains("openai-organization: org-test\r\n"));
        assert!(requests[0].contains("openai-project: proj-test\r\n"));
        assert!(!requests[1].contains("openai-organization:"));
        assert!(!requests[1].contains("openai-project:"));
    }

    #[test]
    fn invalid_project_headers_are_rejected_without_echoing_the_value() {
        for value in ["", "\r\ninjected: bad"] {
            let error = OpenAi::builder().api_key("test").project(value).build().err().unwrap().to_string();
            assert!(error.contains("openai-project"));
            assert!(!error.contains("injected"));
        }
    }

    #[test]
    fn sampling_and_thinking_are_explicit_and_validated() {
        let mut body = serde_json::json!({});
        let mut options = ProviderOptions::default();
        apply_generation_options(&mut body, &options, false).unwrap();
        assert_eq!(body, serde_json::json!({}));
        options.set("top_p", 0.95_f32);
        options.set("min_p", 0.05_f32);
        options.set("thinking", false);
        apply_generation_options(&mut body, &options, false).unwrap();
        assert!((body["top_p"].as_f64().unwrap() - 0.95).abs() < 1e-6);
        assert!((body["min_p"].as_f64().unwrap() - 0.05).abs() < 1e-6);
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        let mut restricted = serde_json::json!({});
        apply_generation_options(&mut restricted, &options, true).unwrap();
        assert!(restricted.get("top_p").is_none());
        assert!(restricted.get("min_p").is_none());
        options.set("top_p", 1.1_f32);
        assert!(apply_generation_options(&mut body, &options, false).is_err());
    }

    #[test]
    fn explicit_thinking_switch_overrides_effort_toggle() {
        let mut body = serde_json::json!({});
        crate::reasoning::apply_chat(&mut body, "deepseek-chat", "high");
        let mut options = ProviderOptions::default();
        options.set("thinking", false);
        apply_generation_options(&mut body, &options, false).unwrap();
        assert_eq!(body["thinking"]["type"], "disabled");
        options.set("thinking", true);
        apply_generation_options(&mut body, &options, false).unwrap();
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], true);
    }

    #[test]
    fn restricted_models_use_completion_tokens() {
        assert!(is_restricted_openai_model("gpt-5.4"));
        assert!(is_restricted_openai_model("gpt-5"));
        assert!(is_restricted_openai_model("openai/gpt-5-mini"));
        assert!(is_restricted_openai_model("o1-preview"));
        assert!(is_restricted_openai_model("o3-mini"));
        assert!(is_restricted_openai_model("o4-mini"));
    }

    #[test]
    fn modern_openai_models_use_responses_for_reasoning_and_tools() {
        use crate::reasoning::uses_responses;
        assert!(uses_responses("gpt-5.6-sol"));
        assert!(uses_responses("gpt-5.6-luna"));
        assert!(uses_responses("gpt-6-astra"));
        assert!(uses_responses("gpt-5.5"));
        assert!(uses_responses("gpt-5.4"));
        // o-series takes a real effort value and rejects "none".
        assert!(!uses_responses("o3-mini"));
        assert!(!uses_responses("o1-preview"));
        // Non-OpenAI backends are untouched.
        assert!(!uses_responses("kimi-k3"));
        assert!(!uses_responses("deepseek-v4-pro"));
    }

    #[test]
    fn other_backends_keep_max_tokens() {
        assert!(!is_restricted_openai_model("gpt-4o"));
        assert!(!is_restricted_openai_model("kimi-k3"));
        assert!(!is_restricted_openai_model("deepseek-reasoner"));
        assert!(!is_restricted_openai_model("gemini-3.1-pro-preview"));
        assert!(!is_restricted_openai_model("mlx-community_Qwen3.8-27B-mxfp8"));
    }
}
