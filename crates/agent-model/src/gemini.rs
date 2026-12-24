use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::config::{ProviderConfig, SecretString};
use crate::error::{http_error, ProviderError, ProviderErrorCode};
use crate::http::{HttpRawResponse, HttpStreamBody, HttpStreamResponse, PreparedRequest};
use crate::provider::WireAdapter;
use crate::sse::{parse_sse_json, read_sse_events};
use crate::types::{
    CancelToken, ChatRequest, ChatResponse, ContentBlock, FinishReason, ResponseFormat, Role,
    StreamEvent, TokenUsage, ToolChoice,
};
use crate::wire::{
    error_from_value, has_header, join_system_messages, merge_extra_body, merge_headers,
    parse_tool_arguments_value, resolve_model,
};

const PROVIDER: &str = "google_gemini";
const DEFAULT_API_VERSION: &str = "v1beta";

pub(crate) struct GeminiAdapter;

impl WireAdapter for GeminiAdapter {
    fn build_request(
        &self,
        config: &ProviderConfig,
        request: &ChatRequest,
        stream: bool,
        api_key: Option<&SecretString>,
    ) -> Result<PreparedRequest, ProviderError> {
        let model = resolve_model(config, request)?;
        crate::wire::ensure_vision_supported(config, &model, &request.messages)?;
        let mut defaults = vec![
            ("content-type".to_string(), "application/json".to_string()),
            (
                "accept".to_string(),
                if stream {
                    "text/event-stream".to_string()
                } else {
                    "application/json".to_string()
                },
            ),
            (
                "user-agent".to_string(),
                format!("clevis-banana-agent-model/{}", env!("CARGO_PKG_VERSION")),
            ),
        ];
        if let Some(key) = api_key {
            if !key.is_empty() {
                defaults.push(("x-goog-api-key".to_string(), key.expose().to_string()));
            }
        }
        let headers = merge_headers(defaults, config, request);
        if !has_header(&headers, &["x-goog-api-key", "authorization"]) {
            return Err(ProviderError::missing_credential(
                PROVIDER,
                config.api_key_env.as_deref(),
            ));
        }

        let generation = config.defaults.resolve(request);
        let system = join_system_messages(&request.messages);
        let mut contents: Vec<Value> = Vec::new();
        let mut tool_names_by_id: BTreeMap<String, String> = BTreeMap::new();
        for message in &request.messages {
            match message.role {
                Role::System => {}
                Role::User => {
                    let text = message.content.clone().unwrap_or_default();
                    if text.is_empty() && message.images.is_empty() {
                        continue;
                    }
                    let mut parts = Vec::new();
                    if !text.is_empty() {
                        parts.push(json!({"text": text}));
                    }
                    for image in &message.images {
                        parts.push(json!({
                            "inlineData": {
                                "mimeType": image.mime,
                                "data": crate::wire::image_base64(image)?,
                            },
                        }));
                    }
                    push_content(&mut contents, "user", parts);
                }
                Role::Assistant => {
                    let mut parts = Vec::new();
                    let text = message.content.clone().unwrap_or_default();
                    if !text.is_empty() {
                        parts.push(json!({"text": text}));
                    }
                    for call in &message.tool_calls {
                        let args = if call.arguments.is_object() {
                            call.arguments.clone()
                        } else if call.arguments.is_null() {
                            json!({})
                        } else {
                            return Err(ProviderError::invalid_request(format!(
                                "tool call \"{}\" arguments must be a JSON object",
                                call.name
                            )));
                        };
                        tool_names_by_id.insert(call.id.clone(), call.name.clone());
                        parts.push(json!({
                            "functionCall": {"name": call.name, "args": args}
                        }));
                    }
                    if !parts.is_empty() {
                        push_content(&mut contents, "model", parts);
                    }
                }
                Role::Tool => {
                    let name = message
                        .name
                        .clone()
                        .or_else(|| {
                            message
                                .tool_call_id
                                .as_ref()
                                .and_then(|id| tool_names_by_id.get(id).cloned())
                        })
                        .ok_or_else(|| {
                            ProviderError::invalid_request(
                                "Gemini tool message requires name or matching tool_call_id",
                            )
                        })?;
                    let content = message.content.clone().unwrap_or_default();
                    let response = if message.is_error == Some(true) {
                        json!({"error": content})
                    } else {
                        match serde_json::from_str::<Value>(&content) {
                            Ok(Value::Object(object)) => Value::Object(object),
                            _ => json!({"content": content}),
                        }
                    };
                    push_content(
                        &mut contents,
                        "user",
                        vec![json!({"functionResponse": {"name": name, "response": response}})],
                    );
                }
            }
        }

        let mut body = Map::new();
        body.insert("contents".into(), Value::Array(contents));
        if !system.is_empty() {
            body.insert(
                "systemInstruction".into(),
                json!({"parts": [{"text": system}]}),
            );
        }
        if !request.tools.is_empty() {
            let declarations = request
                .tools
                .iter()
                .map(|tool| {
                    let mut object = Map::new();
                    object.insert("name".into(), json!(tool.name));
                    if !tool.description.is_empty() {
                        object.insert("description".into(), json!(tool.description));
                    }
                    object.insert("parameters".into(), tool.parameters.clone());
                    Value::Object(object)
                })
                .collect::<Vec<_>>();
            body.insert(
                "tools".into(),
                json!([{"functionDeclarations": declarations}]),
            );
        }
        if let Some(choice) = &request.tool_choice {
            if !request.tools.is_empty() {
                let (mode, allowed) = match choice {
                    ToolChoice::Auto => ("AUTO", None),
                    ToolChoice::None => ("NONE", None),
                    ToolChoice::Required => ("ANY", None),
                    ToolChoice::Tool(name) => ("ANY", Some(vec![name.clone()])),
                };
                let mut calling = Map::new();
                calling.insert("mode".into(), json!(mode));
                if let Some(allowed) = allowed {
                    calling.insert("allowedFunctionNames".into(), json!(allowed));
                }
                body.insert(
                    "toolConfig".into(),
                    json!({"functionCallingConfig": Value::Object(calling)}),
                );
            }
        }
        let mut generation_config = Map::new();
        if let Some(temperature) = generation.temperature {
            generation_config.insert("temperature".into(), json!(temperature));
        }
        if let Some(top_p) = generation.top_p {
            generation_config.insert("topP".into(), json!(top_p));
        }
        if let Some(top_k) = generation.top_k {
            generation_config.insert("topK".into(), json!(top_k));
        }
        if let Some(max_tokens) = generation.max_tokens {
            generation_config.insert("maxOutputTokens".into(), json!(max_tokens));
        }
        if !generation.stop.is_empty() {
            generation_config.insert("stopSequences".into(), json!(generation.stop));
        }
        match &request.response_format {
            None | Some(ResponseFormat::Text) => {}
            Some(ResponseFormat::JsonObject) => {
                generation_config.insert("responseMimeType".into(), json!("application/json"));
            }
            Some(ResponseFormat::JsonSchema { schema, .. }) => {
                generation_config.insert("responseMimeType".into(), json!("application/json"));
                generation_config.insert("responseSchema".into(), sanitize_gemini_schema(schema));
            }
        }
        if let Some(reasoning) = &generation.reasoning {
            let mut thinking = Map::new();
            if reasoning.enabled == Some(false) {
                thinking.insert("thinkingBudget".into(), json!(0));
            } else {
                if let Some(effort) = &reasoning.effort {
                    let level = match effort.to_ascii_lowercase().as_str() {
                        "minimal" => "MINIMAL",
                        "low" => "LOW",
                        "medium" => "MEDIUM",
                        "high" | "xhigh" | "max" => "HIGH",
                        other => {
                            return Err(ProviderError::new(
                                ProviderErrorCode::UnsupportedOption,
                                format!("unsupported Gemini reasoning effort: {other}"),
                            )
                            .with_provider(PROVIDER));
                        }
                    };
                    thinking.insert("thinkingLevel".into(), json!(level));
                } else if let Some(budget) = reasoning.budget_tokens {
                    thinking.insert("thinkingBudget".into(), json!(budget));
                }
                if reasoning.enabled == Some(true)
                    || reasoning.budget_tokens.is_some()
                    || reasoning.effort.is_some()
                {
                    let include = reasoning.include_thoughts.unwrap_or(true);
                    thinking.insert("includeThoughts".into(), json!(include));
                } else if let Some(include) = reasoning.include_thoughts {
                    thinking.insert("includeThoughts".into(), json!(include));
                }
            }
            if !thinking.is_empty() {
                generation_config.insert("thinkingConfig".into(), Value::Object(thinking));
            }
        }
        if !generation_config.is_empty() {
            body.insert("generationConfig".into(), Value::Object(generation_config));
        }
        let body = merge_extra_body(Value::Object(body), config, request)?;
        let bytes = serde_json::to_vec(&body).map_err(|error| {
            ProviderError::invalid_request(format!("failed to encode request body: {error}"))
        })?;
        let base = config.base_url_or_default()?;
        let version = config
            .compat
            .gemini_api_version
            .as_deref()
            .unwrap_or(DEFAULT_API_VERSION);
        Ok(PreparedRequest {
            url: gemini_endpoint(&base, version, &model, stream),
            headers,
            body: bytes,
        })
    }

    fn parse_response(&self, raw: HttpRawResponse) -> Result<ChatResponse, ProviderError> {
        if !(200..300).contains(&raw.status) {
            return Err(self.parse_error(raw.status, &raw.headers, &raw.body));
        }
        let value: Value = serde_json::from_slice(&raw.body).map_err(|error| {
            ProviderError::malformed_response(PROVIDER, format!("invalid JSON response: {error}"))
        })?;
        if value.get("candidates").is_none() && value.get("error").is_some() {
            return Err(error_from_value(PROVIDER, &value));
        }
        if let Some(reason) = value
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
        {
            return Err(ProviderError::new(
                ProviderErrorCode::ContentRefused,
                format!("Gemini blocked the prompt: {reason}"),
            )
            .with_provider(PROVIDER));
        }
        let id = value
            .get("responseId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let model = value
            .get("modelVersion")
            .and_then(Value::as_str)
            .map(str::to_string);
        let candidate = value
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|candidates| candidates.first())
            .ok_or_else(|| {
                ProviderError::malformed_response(PROVIDER, "response has no candidates")
            })?;
        let mut blocks = Vec::new();
        if let Some(parts) = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
        {
            let mut tool_index = 0usize;
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        if !text.is_empty() {
                            blocks.push(ContentBlock::Reasoning {
                                text: text.to_string(),
                                signature: part
                                    .get("thoughtSignature")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                            });
                        }
                    } else if !text.is_empty() {
                        blocks.push(ContentBlock::Text {
                            text: text.to_string(),
                        });
                    }
                } else if let Some(call) = part.get("functionCall") {
                    let name = call
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| {
                            ProviderError::malformed_response(
                                PROVIDER,
                                "functionCall is missing name",
                            )
                        })?
                        .to_string();
                    let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    let (arguments, arguments_json) = parse_tool_arguments_value(&name, &args)?;
                    let id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .or_else(|| part.get("id").and_then(Value::as_str))
                        .filter(|value| !value.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{tool_index}"));
                    tool_index += 1;
                    blocks.push(ContentBlock::ToolCall {
                        id,
                        name,
                        arguments,
                        arguments_json,
                    });
                }
            }
        }
        let raw_finish = candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .map(str::to_string);
        let has_tool_calls = blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolCall { .. }));
        let finish_reason = map_finish_reason(raw_finish.as_deref(), has_tool_calls);
        let usage = value
            .get("usageMetadata")
            .map(map_usage)
            .unwrap_or_default();
        let response =
            ChatResponse::from_blocks(id, model, blocks, finish_reason, raw_finish, usage);
        if response.blocks.is_empty() && response.finish_reason == FinishReason::Stop {
            return Err(ProviderError::empty_response(PROVIDER));
        }
        Ok(response)
    }

    fn parse_stream(
        &self,
        response: HttpStreamResponse,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(StreamEvent) -> Result<(), ProviderError>,
    ) -> Result<ChatResponse, ProviderError> {
        let mut reader = match response.body {
            HttpStreamBody::Reader(reader) => reader,
            HttpStreamBody::Bytes(bytes) => {
                let raw = HttpRawResponse {
                    status: response.status,
                    headers: response.headers,
                    body: bytes,
                };
                let parsed = self.parse_response(raw)?;
                if !parsed.usage.is_zero() {
                    sink(StreamEvent::Usage {
                        usage: parsed.usage.clone(),
                    })?;
                }
                sink(StreamEvent::Finish {
                    finish_reason: parsed.finish_reason.clone(),
                    usage: parsed.usage.clone(),
                    response: parsed.clone(),
                })?;
                return Ok(parsed);
            }
        };
        let mut state = GeminiStreamState::default();
        read_sse_events(reader.as_mut(), cancel, PROVIDER, |event| {
            let value = match parse_sse_json(&event, PROVIDER)? {
                Some(value) => value,
                None => return Ok(()),
            };
            if value.get("candidates").is_none() && value.get("error").is_some() {
                return Err(error_from_value(PROVIDER, &value));
            }
            if let Some(reason) = value
                .pointer("/promptFeedback/blockReason")
                .and_then(Value::as_str)
            {
                return Err(ProviderError::new(
                    ProviderErrorCode::ContentRefused,
                    format!("Gemini blocked the prompt: {reason}"),
                )
                .with_provider(PROVIDER));
            }
            if state.id.is_none() {
                state.id = value
                    .get("responseId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            if state.model.is_none() {
                state.model = value
                    .get("modelVersion")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            if let Some(usage) = value.get("usageMetadata") {
                state.usage = map_usage(usage);
                state.saw_usage = true;
            }
            let Some(candidate) = value
                .get("candidates")
                .and_then(Value::as_array)
                .and_then(|candidates| candidates.first())
            else {
                return Ok(());
            };
            if let Some(parts) = candidate
                .pointer("/content/parts")
                .and_then(Value::as_array)
            {
                for part in parts {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        if text.is_empty() {
                            continue;
                        }
                        if part.get("thought").and_then(Value::as_bool) == Some(true) {
                            state.reasoning.push_str(text);
                            sink(StreamEvent::ReasoningDelta {
                                index: 0,
                                text: text.to_string(),
                            })?;
                        } else {
                            state.text.push_str(text);
                            sink(StreamEvent::TextDelta {
                                index: 0,
                                text: text.to_string(),
                            })?;
                        }
                    } else if let Some(call) = part.get("functionCall") {
                        let name = call
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                            .ok_or_else(|| {
                                ProviderError::malformed_response(
                                    PROVIDER,
                                    "functionCall is missing name",
                                )
                            })?
                            .to_string();
                        let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                        let (arguments, arguments_json) = parse_tool_arguments_value(&name, &args)?;
                        let index = state.tool_calls.len();
                        let id = call
                            .get("id")
                            .and_then(Value::as_str)
                            .or_else(|| part.get("id").and_then(Value::as_str))
                            .filter(|value| !value.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_{index}"));
                        sink(StreamEvent::ToolCallDelta {
                            index,
                            id: Some(id.clone()),
                            name: Some(name.clone()),
                            arguments_delta: arguments_json.clone(),
                        })?;
                        state.tool_calls.push((id, name, arguments, arguments_json));
                    }
                }
            }
            if let Some(finish) = candidate.get("finishReason").and_then(Value::as_str) {
                state.raw_finish_reason = Some(finish.to_string());
                state.finish_reason = Some(map_finish_reason(
                    Some(finish),
                    !state.tool_calls.is_empty(),
                ));
            }
            Ok(())
        })?;
        if cancel.is_cancelled() {
            return Err(ProviderError::cancelled().with_provider(PROVIDER));
        }
        let mut finish_reason = match state.finish_reason {
            Some(reason) => reason,
            None if !state.tool_calls.is_empty() => FinishReason::ToolCalls,
            None if !state.text.is_empty() || !state.reasoning.is_empty() => FinishReason::Stop,
            None => {
                return Err(ProviderError::stream_closed(
                    PROVIDER,
                    "stream ended without content or finishReason",
                ))
            }
        };
        if finish_reason == FinishReason::Stop && !state.tool_calls.is_empty() {
            finish_reason = FinishReason::ToolCalls;
        }
        let mut blocks = Vec::new();
        if !state.text.is_empty() {
            blocks.push(ContentBlock::Text { text: state.text });
        }
        if !state.reasoning.is_empty() {
            blocks.push(ContentBlock::Reasoning {
                text: state.reasoning,
                signature: None,
            });
        }
        for (id, name, arguments, arguments_json) in state.tool_calls {
            blocks.push(ContentBlock::ToolCall {
                id,
                name,
                arguments,
                arguments_json,
            });
        }
        let response = ChatResponse::from_blocks(
            state.id,
            state.model,
            blocks,
            finish_reason.clone(),
            state.raw_finish_reason,
            state.usage.clone(),
        );
        if response.blocks.is_empty() && finish_reason == FinishReason::Stop {
            return Err(ProviderError::empty_response(PROVIDER));
        }
        if state.saw_usage || !state.usage.is_zero() {
            sink(StreamEvent::Usage {
                usage: state.usage.clone(),
            })?;
        }
        sink(StreamEvent::Finish {
            finish_reason,
            usage: state.usage,
            response: response.clone(),
        })?;
        Ok(response)
    }

    fn parse_error(
        &self,
        status: u16,
        headers: &BTreeMap<String, String>,
        body: &[u8],
    ) -> ProviderError {
        http_error(PROVIDER, status, headers, body)
    }
}

fn push_content(contents: &mut Vec<Value>, role: &str, mut parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    let can_merge = contents
        .last()
        .and_then(|content| content.get("role"))
        .and_then(Value::as_str)
        == Some(role);
    if can_merge {
        if let Some(last) = contents.last_mut() {
            if let Some(Value::Array(existing)) = last.get_mut("parts") {
                existing.append(&mut parts);
                return;
            }
        }
    }
    contents.push(json!({"role": role, "parts": Value::Array(parts)}));
}

fn gemini_endpoint(base: &str, version: &str, model: &str, stream: bool) -> String {
    let base = base.trim_end_matches('/');
    let root = base.strip_suffix("/models").unwrap_or(base);
    let version = version.trim_matches('/');
    let prefix = if root.ends_with("/v1beta") || root.ends_with("/v1") || root.ends_with("/v1alpha")
    {
        root.to_string()
    } else {
        format!("{root}/{version}")
    };
    let model_id = model.strip_prefix("models/").unwrap_or(model);
    let method = if stream {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    let query = if stream { "?alt=sse" } else { "" };
    format!(
        "{prefix}/models/{}:{method}{query}",
        encode_path_segment(model_id)
    )
}

fn sanitize_gemini_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(object) => {
            let mut sanitized = Map::new();
            for (key, value) in object {
                if matches!(
                    key.as_str(),
                    "additionalProperties" | "$schema" | "$id" | "$defs" | "definitions"
                ) {
                    continue;
                }
                sanitized.insert(key.clone(), sanitize_gemini_schema(value));
            }
            Value::Object(sanitized)
        }
        Value::Array(items) => Value::Array(items.iter().map(sanitize_gemini_schema).collect()),
        other => other.clone(),
    }
}

fn encode_path_segment(input: &str) -> String {
    let mut output = String::new();
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                output.push(byte as char)
            }
            _ => output.push_str(&format!("%{byte:02X}")),
        }
    }
    output
}

fn map_finish_reason(raw: Option<&str>, has_tool_calls: bool) -> FinishReason {
    match raw {
        Some("STOP") | None => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some("MAX_TOKENS") => FinishReason::MaxTokens,
        Some("SAFETY")
        | Some("RECITATION")
        | Some("BLOCKLIST")
        | Some("PROHIBITED_CONTENT")
        | Some("SPII") => FinishReason::ContentFilter,
        Some(_) => FinishReason::Unknown,
    }
}

fn map_usage(value: &Value) -> TokenUsage {
    let prompt = value
        .get("promptTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let candidates = value
        .get("candidatesTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let thoughts = value
        .get("thoughtsTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = value
        .get("cachedContentTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = value.get("totalTokenCount").and_then(Value::as_u64);
    let input = prompt.saturating_sub(cached);
    let output = candidates + thoughts;
    let derived = input + output + cached;
    TokenUsage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: total.or(
            if prompt > 0 || candidates > 0 || thoughts > 0 || cached > 0 {
                Some(derived)
            } else {
                None
            },
        ),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        reasoning_tokens: thoughts,
    }
}

#[derive(Default)]
struct GeminiStreamState {
    id: Option<String>,
    model: Option<String>,
    text: String,
    reasoning: String,
    tool_calls: Vec<(String, String, Value, String)>,
    finish_reason: Option<FinishReason>,
    raw_finish_reason: Option<String>,
    usage: TokenUsage,
    saw_usage: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CompatConfig, ProviderKind};
    use crate::types::{ChatMessage, ReasoningOptions, ToolCall, ToolDefinition};

    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::GoogleGemini,
            base_url: Some("http://127.0.0.1:9".into()),
            api_key: Some(SecretString::new("gem-key")),
            model: Some("gemini-test".into()),
            compat: CompatConfig {
                gemini_api_version: Some("v1beta".into()),
                ..CompatConfig::default()
            },
            ..ProviderConfig::default()
        }
    }

    #[test]
    fn request_mapping_covers_gemini_shapes_and_params() {
        let adapter = GeminiAdapter;
        let request = ChatRequest {
            messages: vec![
                ChatMessage::system("system prompt"),
                ChatMessage::user("hello"),
                ChatMessage {
                    role: Role::Assistant,
                    content: Some("calling".into()),
                    tool_calls: vec![ToolCall {
                        id: "call_1".into(),
                        name: "click".into(),
                        arguments: json!({"target": "banana.button"}),
                        arguments_json: None,
                    }],
                    ..ChatMessage::assistant("")
                },
                ChatMessage::tool("call_1", None, "{\"ok\":true}"),
            ],
            tools: vec![ToolDefinition {
                name: "click".into(),
                description: "Click".into(),
                parameters: json!({"type": "object"}),
                strict: None,
            }],
            tool_choice: Some(ToolChoice::Tool("click".into())),
            response_format: Some(ResponseFormat::JsonSchema {
                name: "plan".into(),
                schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {"kind": {"type": "string"}}
                }),
                strict: None,
                description: None,
            }),
            temperature: Some(0.4),
            top_p: Some(0.7),
            top_k: Some(16),
            max_tokens: Some(1024),
            stop: vec!["END".into()],
            reasoning: Some(ReasoningOptions {
                effort: Some("medium".into()),
                budget_tokens: Some(2048),
                include_thoughts: Some(true),
                enabled: Some(true),
            }),
            headers: BTreeMap::from([("x-request".into(), "req".into())]),
            extra_body: Some(json!({"safetySettings": [{"category": "HARM"}]})),
            ..ChatRequest::default()
        };
        let cfg = config();
        let prepared = adapter
            .build_request(&cfg, &request, false, cfg.api_key.as_ref())
            .unwrap();
        assert_eq!(
            prepared.url,
            "http://127.0.0.1:9/v1beta/models/gemini-test:generateContent"
        );
        assert_eq!(
            prepared.headers.get("x-goog-api-key").map(String::as_str),
            Some("gem-key")
        );
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(
            body["systemInstruction"]["parts"][0]["text"],
            "system prompt"
        );
        assert_eq!(body["contents"][0]["role"], "user");
        assert_eq!(body["contents"][1]["role"], "model");
        assert_eq!(
            body["contents"][1]["parts"][1]["functionCall"]["name"],
            "click"
        );
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"]["name"],
            "click"
        );
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"]["response"]["ok"],
            true
        );
        assert_eq!(body["tools"][0]["functionDeclarations"][0]["name"], "click");
        assert_eq!(body["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
        assert_eq!(
            body["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"][0],
            "click"
        );
        assert_eq!(body["generationConfig"]["temperature"], 0.4);
        assert_eq!(body["generationConfig"]["topP"], 0.7);
        assert_eq!(body["generationConfig"]["topK"], 16);
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 1024);
        assert_eq!(body["generationConfig"]["stopSequences"][0], "END");
        assert_eq!(
            body["generationConfig"]["responseMimeType"],
            "application/json"
        );
        assert_eq!(body["generationConfig"]["responseSchema"]["type"], "object");
        assert!(body["generationConfig"]["responseSchema"]
            .get("additionalProperties")
            .is_none());
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MEDIUM"
        );
        assert!(body["generationConfig"]["thinkingConfig"]
            .get("thinkingBudget")
            .is_none());
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );
        assert_eq!(body["safetySettings"][0]["category"], "HARM");
    }

    #[test]
    fn budget_only_reasoning_maps_thinking_budget() {
        let adapter = GeminiAdapter;
        let cfg = config();
        let request = ChatRequest {
            messages: vec![ChatMessage::user("hi")],
            reasoning: Some(ReasoningOptions {
                enabled: Some(true),
                budget_tokens: Some(512),
                ..ReasoningOptions::default()
            }),
            ..ChatRequest::default()
        };
        let prepared = adapter
            .build_request(&cfg, &request, false, cfg.api_key.as_ref())
            .unwrap();
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            512
        );
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );
    }

    #[test]
    fn response_mapping_extracts_thoughts_function_calls_and_usage() {
        let adapter = GeminiAdapter;
        let body = json!({
            "responseId": "resp_1",
            "modelVersion": "gemini-test",
            "candidates": [{
                "content": {"role": "model", "parts": [
                    {"text": "thinking", "thought": true},
                    {"text": "hello"},
                    {"functionCall": {"name": "click", "args": {"target": "banana.button"}}}
                ]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 20,
                "thoughtsTokenCount": 5,
                "cachedContentTokenCount": 10,
                "totalTokenCount": 135
            }
        });
        let response = adapter
            .parse_response(HttpRawResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: serde_json::to_vec(&body).unwrap(),
            })
            .unwrap();
        assert_eq!(response.content, "hello");
        assert_eq!(response.reasoning.as_deref(), Some("thinking"));
        assert_eq!(response.tool_calls[0].name, "click");
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
        assert_eq!(response.usage.input_tokens, 90);
        assert_eq!(response.usage.output_tokens, 25);
        assert_eq!(response.usage.reasoning_tokens, 5);
        assert_eq!(response.usage.cache_read_tokens, 10);
        assert_eq!(response.usage.total_tokens, Some(135));
    }

    #[test]
    fn stream_mapping_handles_gemini_sse_chunks() {
        let adapter = GeminiAdapter;
        let chunk1 = json!({
            "responseId": "resp_1",
            "candidates": [{"content": {"parts": [{"text": "hel"}]}}]
        });
        let chunk2 = json!({
            "candidates": [{"content": {"parts": [{"text": "lo"}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 2, "candidatesTokenCount": 1}
        });
        let sse = format!("data: {}\n\ndata: {}\n\n", chunk1, chunk2);
        let mut events = Vec::new();
        let response = adapter
            .parse_stream(
                HttpStreamResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: HttpStreamBody::Reader(Box::new(std::io::Cursor::new(sse.into_bytes()))),
                },
                &CancelToken::new(),
                &mut |event| {
                    events.push(event);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(response.content, "hello");
        assert_eq!(response.finish_reason, FinishReason::Stop);
        assert_eq!(response.usage.input_tokens, 2);
        assert_eq!(response.usage.output_tokens, 1);
        assert!(events
            .iter()
            .any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "hel")));
        assert!(events
            .iter()
            .any(|event| matches!(event, StreamEvent::Finish { .. })));
    }
}

#[cfg(test)]
mod image_payload_tests {
    use super::*;
    use crate::config::{ProviderConfig, ProviderKind, SecretString};
    use crate::types::{ChatMessage, ImagePart};
    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::GoogleGemini,
            base_url: Some("http://127.0.0.1:9".into()),
            api_key: Some(SecretString::new("gem-key")),
            model: Some("gemini-vision".into()),
            ..ProviderConfig::default()
        }
    }
    fn image_request() -> ChatRequest {
        let mut message = ChatMessage::user("describe this");
        message.images = vec![ImagePart::new("img-1.png", "image/png", vec![1, 2, 3, 4])];
        ChatRequest {
            messages: vec![message],
            ..ChatRequest::default()
        }
    }
    #[test]
    fn sends_inline_data_part_and_rejects_non_vision_configuration() {
        let adapter = GeminiAdapter;
        let cfg = config();
        let prepared = adapter
            .build_request(&cfg, &image_request(), false, cfg.api_key.as_ref())
            .unwrap();
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        let parts = &body["contents"][0]["parts"];
        assert_eq!(parts[0]["text"], "describe this");
        assert_eq!(parts[1]["inlineData"]["mimeType"], "image/png");
        assert_eq!(parts[1]["inlineData"]["data"], "AQIDBA==");
        let mut no_vision = config();
        no_vision.model_capabilities.insert(
            "gemini-vision".into(),
            crate::capabilities::ModelCapabilityOverride {
                vision: Some(false),
                ..Default::default()
            },
        );
        let error = adapter
            .build_request(
                &no_vision,
                &image_request(),
                false,
                no_vision.api_key.as_ref(),
            )
            .unwrap_err();
        assert!(
            error.message.contains("does not support image input"),
            "{}",
            error.message
        );
    }
}
