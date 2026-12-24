use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::config::{OpenAiMaxTokensField, ProviderConfig, SecretString};
use crate::error::{http_error, ProviderError};
use crate::http::{HttpRawResponse, HttpStreamBody, HttpStreamResponse, PreparedRequest};
use crate::provider::WireAdapter;
use crate::sse::{parse_sse_json, read_sse_events};
use crate::types::{
    CancelToken, ChatMessage, ChatRequest, ChatResponse, ContentBlock, FinishReason,
    ResponseFormat, Role, StreamEvent, TokenUsage, ToolChoice,
};
use crate::wire::{
    error_from_value, has_header, merge_extra_body, merge_headers, parse_tool_arguments,
    resolve_model, tool_arguments_string,
};

const PROVIDER: &str = "openai_chat_completions";

pub(crate) struct OpenAiAdapter;

impl WireAdapter for OpenAiAdapter {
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
                defaults.push((
                    "authorization".to_string(),
                    format!("Bearer {}", key.expose()),
                ));
            }
        }
        let headers = merge_headers(defaults, config, request);
        if !has_header(&headers, &["authorization", "api-key"]) {
            return Err(ProviderError::missing_credential(
                PROVIDER,
                config.api_key_env.as_deref(),
            ));
        }

        let generation = config.defaults.resolve(request);
        let mut messages = Vec::new();
        for message in &request.messages {
            match message.role {
                Role::System => {
                    let role = if config.compat.openai_developer_role.unwrap_or(false) {
                        "developer"
                    } else {
                        "system"
                    };
                    messages.push(json!({
                        "role": role,
                        "content": message.content.clone().unwrap_or_default(),
                    }));
                }
                Role::User => {
                    if message.images.is_empty() {
                        messages.push(json!({
                            "role": "user",
                            "content": message.content.clone().unwrap_or_default(),
                        }));
                    } else {
                        let mut parts = Vec::new();
                        if let Some(text) =
                            message.content.as_deref().filter(|text| !text.is_empty())
                        {
                            parts.push(json!({"type": "text", "text": text}));
                        }
                        for image in &message.images {
                            parts.push(json!({
                                "type": "image_url",
                                "image_url": {"url": crate::wire::image_data_uri(image)?},
                            }));
                        }
                        messages.push(json!({"role": "user", "content": parts}));
                    }
                }
                Role::Assistant => {
                    if let Some(value) = openai_assistant_message(message, config) {
                        messages.push(value);
                    }
                }
                Role::Tool => {
                    let tool_call_id = message.tool_call_id.clone().ok_or_else(|| {
                        ProviderError::invalid_request("tool message requires tool_call_id")
                    })?;
                    let mut object = Map::new();
                    object.insert("role".into(), json!("tool"));
                    object.insert("tool_call_id".into(), json!(tool_call_id));
                    object.insert(
                        "content".into(),
                        json!(message.content.clone().unwrap_or_default()),
                    );
                    if config.compat.openai_tool_result_name.unwrap_or(false) {
                        if let Some(name) = &message.name {
                            object.insert("name".into(), json!(name));
                        }
                    }
                    messages.push(Value::Object(object));
                }
            }
        }

        let mut body = Map::new();
        body.insert("model".into(), json!(model));
        body.insert("messages".into(), Value::Array(messages));
        body.insert("stream".into(), json!(stream));
        if stream && config.compat.openai_stream_include_usage.unwrap_or(true) {
            body.insert("stream_options".into(), json!({"include_usage": true}));
        }
        if let Some(temperature) = generation.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
        if let Some(top_p) = generation.top_p {
            body.insert("top_p".into(), json!(top_p));
        }
        if let Some(max_tokens) = generation.max_tokens {
            let field = match config.compat.openai_max_tokens_field.unwrap_or_default() {
                OpenAiMaxTokensField::MaxTokens => "max_tokens",
                OpenAiMaxTokensField::MaxCompletionTokens => "max_completion_tokens",
            };
            body.insert(field.into(), json!(max_tokens));
        }
        if !generation.stop.is_empty() {
            body.insert("stop".into(), json!(generation.stop));
        }
        if !request.tools.is_empty() {
            let tools = request
                .tools
                .iter()
                .map(|tool| {
                    let mut function = Map::new();
                    function.insert("name".into(), json!(tool.name));
                    if !tool.description.is_empty() {
                        function.insert("description".into(), json!(tool.description));
                    }
                    function.insert("parameters".into(), tool.parameters.clone());
                    if let Some(strict) = tool.strict {
                        function.insert("strict".into(), json!(strict));
                    }
                    json!({"type": "function", "function": Value::Object(function)})
                })
                .collect::<Vec<_>>();
            body.insert("tools".into(), Value::Array(tools));
        }
        if let Some(choice) = &request.tool_choice {
            body.insert(
                "tool_choice".into(),
                match choice {
                    ToolChoice::Auto => json!("auto"),
                    ToolChoice::None => json!("none"),
                    ToolChoice::Required => json!("required"),
                    ToolChoice::Tool(name) => {
                        json!({"type": "function", "function": {"name": name}})
                    }
                },
            );
        }
        if let Some(format) = &request.response_format {
            match format {
                ResponseFormat::Text => {}
                ResponseFormat::JsonObject => {
                    body.insert("response_format".into(), json!({"type": "json_object"}));
                }
                ResponseFormat::JsonSchema {
                    name,
                    schema,
                    strict,
                    description,
                } => {
                    let mut json_schema = Map::new();
                    json_schema.insert("name".into(), json!(name));
                    json_schema.insert("schema".into(), schema.clone());
                    if let Some(strict) = strict {
                        json_schema.insert("strict".into(), json!(strict));
                    }
                    if let Some(description) = description {
                        json_schema.insert("description".into(), json!(description));
                    }
                    body.insert(
                        "response_format".into(),
                        json!({"type": "json_schema", "json_schema": Value::Object(json_schema)}),
                    );
                }
            }
        }
        if let Some(reasoning) = &generation.reasoning {
            if let Some(effort) = &reasoning.effort {
                body.insert("reasoning_effort".into(), json!(effort));
            } else if reasoning.enabled == Some(false) {
                body.insert("reasoning_effort".into(), json!("none"));
            }
        }
        let body = merge_extra_body(Value::Object(body), config, request)?;
        let bytes = serde_json::to_vec(&body).map_err(|error| {
            ProviderError::invalid_request(format!("failed to encode request body: {error}"))
        })?;
        let base = config.base_url_or_default()?;
        Ok(PreparedRequest {
            url: openai_endpoint(&base),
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
        if value.get("choices").is_none() && value.get("error").is_some() {
            return Err(error_from_value(PROVIDER, &value));
        }
        let id = value.get("id").and_then(Value::as_str).map(str::to_string);
        let model = value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string);
        let choice = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .ok_or_else(|| {
                ProviderError::malformed_response(PROVIDER, "response has no choices")
            })?;
        let message = choice.get("message").unwrap_or(choice);
        let mut blocks = Vec::new();
        if let Some(text) = extract_text_content(message.get("content")) {
            if !text.is_empty() {
                blocks.push(ContentBlock::Text { text });
            }
        }
        if let Some(reasoning) = extract_reasoning(message) {
            if !reasoning.is_empty() {
                blocks.push(ContentBlock::Reasoning {
                    text: reasoning,
                    signature: None,
                });
            }
        }
        if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
            for (index, call) in tool_calls.iter().enumerate() {
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{index}"));
                let name = call
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if name.is_empty() {
                    return Err(ProviderError::malformed_response(
                        PROVIDER,
                        "tool call is missing function.name",
                    ));
                }
                let raw_arguments = call
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}");
                let (arguments, arguments_json) = parse_tool_arguments(&name, raw_arguments)?;
                blocks.push(ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                    arguments_json,
                });
            }
        }
        let raw_finish = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        let has_tool_calls = blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolCall { .. }));
        let finish_reason = map_finish_reason(raw_finish.as_deref(), has_tool_calls);
        let usage = value.get("usage").map(map_usage).unwrap_or_default();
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
        let mut state = OpenAiStreamState::default();
        read_sse_events(reader.as_mut(), cancel, PROVIDER, |event| {
            if state.done {
                return Ok(());
            }
            let data = event.data.trim();
            if data.is_empty() {
                return Ok(());
            }
            if data == "[DONE]" {
                state.done = true;
                return Ok(());
            }
            let value = match parse_sse_json(&event, PROVIDER)? {
                Some(value) => value,
                None => return Ok(()),
            };
            if value.get("choices").is_none() && value.get("error").is_some() {
                return Err(error_from_value(PROVIDER, &value));
            }
            if state.id.is_none() {
                state.id = value.get("id").and_then(Value::as_str).map(str::to_string);
            }
            if state.model.is_none() {
                state.model = value
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
                state.usage = map_usage(usage);
                state.saw_usage = true;
            }
            let Some(choice) = value
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|choices| choices.first())
            else {
                return Ok(());
            };
            if let Some(finish) = choice.get("finish_reason").and_then(Value::as_str) {
                state.raw_finish_reason = Some(finish.to_string());
                state.finish_reason = Some(map_finish_reason(
                    Some(finish),
                    !state.tool_calls.is_empty(),
                ));
            }
            let delta = choice.get("delta").or_else(|| choice.get("message"));
            let Some(delta) = delta else {
                return Ok(());
            };
            if let Some(text) = extract_text_content(delta.get("content")) {
                if !text.is_empty() {
                    state.text.push_str(&text);
                    sink(StreamEvent::TextDelta { index: 0, text })?;
                }
            }
            if let Some(reasoning) = extract_reasoning(delta) {
                if !reasoning.is_empty() {
                    state.reasoning.push_str(&reasoning);
                    sink(StreamEvent::ReasoningDelta {
                        index: 0,
                        text: reasoning,
                    })?;
                }
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for (position, call) in tool_calls.iter().enumerate() {
                    let index = call
                        .get("index")
                        .and_then(Value::as_u64)
                        .map(|value| value as usize)
                        .unwrap_or(position);
                    let id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_string);
                    let name = call
                        .pointer("/function/name")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_string);
                    let arguments_delta = call
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let entry = state.tool_calls.entry(index).or_default();
                    if let Some(id) = &id {
                        if entry.id.is_empty() {
                            entry.id = id.clone();
                        }
                    }
                    if let Some(name) = &name {
                        if entry.name.is_empty() {
                            entry.name = name.clone();
                        }
                    }
                    entry.arguments_json.push_str(&arguments_delta);
                    sink(StreamEvent::ToolCallDelta {
                        index,
                        id,
                        name,
                        arguments_delta,
                    })?;
                }
            }
            Ok(())
        })?;
        if cancel.is_cancelled() {
            return Err(ProviderError::cancelled().with_provider(PROVIDER));
        }
        if state.finish_reason.is_none() {
            return Err(ProviderError::stream_closed(
                PROVIDER,
                "stream ended without finish_reason",
            ));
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
        let mut has_tool_calls = false;
        for (index, accum) in state.tool_calls {
            let id = if accum.id.is_empty() {
                format!("call_{index}")
            } else {
                accum.id
            };
            if accum.name.is_empty() {
                return Err(ProviderError::malformed_response(
                    PROVIDER,
                    "streamed tool call is missing function.name",
                ));
            }
            let (arguments, arguments_json) =
                parse_tool_arguments(&accum.name, &accum.arguments_json)?;
            has_tool_calls = true;
            blocks.push(ContentBlock::ToolCall {
                id,
                name: accum.name,
                arguments,
                arguments_json,
            });
        }
        let mut finish_reason = state.finish_reason.unwrap_or(FinishReason::Stop);
        if finish_reason == FinishReason::Stop && has_tool_calls {
            finish_reason = FinishReason::ToolCalls;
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

fn openai_assistant_message(message: &ChatMessage, config: &ProviderConfig) -> Option<Value> {
    let content = message.content.clone().unwrap_or_default();
    let has_tool_calls = !message.tool_calls.is_empty();
    let reasoning = message
        .reasoning
        .as_deref()
        .filter(|reasoning| !reasoning.is_empty());
    if content.is_empty() && !has_tool_calls && reasoning.is_none() {
        return None;
    }
    let mut object = Map::new();
    object.insert("role".into(), json!("assistant"));
    if !content.is_empty() {
        object.insert("content".into(), json!(content));
    } else if has_tool_calls || reasoning.is_some() {
        object.insert("content".into(), Value::Null);
    }
    if has_tool_calls {
        let tool_calls = message
            .tool_calls
            .iter()
            .map(|call| {
                json!({
                    "id": call.id,
                    "type": "function",
                    "function": {
                        "name": call.name,
                        "arguments": tool_arguments_string(call),
                    }
                })
            })
            .collect::<Vec<_>>();
        object.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    if let (Some(field), Some(reasoning)) =
        (config.compat.openai_reasoning_field.as_deref(), reasoning)
    {
        object.insert(field.to_string(), json!(reasoning));
    }
    Some(Value::Object(object))
}

fn extract_text_content(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(|part| {
                    part.get("text")
                        .and_then(Value::as_str)
                        .or_else(|| part.as_str())
                })
                .collect::<Vec<_>>()
                .join(""),
        ),
        _ => None,
    }
}

fn extract_reasoning(value: &Value) -> Option<String> {
    for field in ["reasoning_content", "reasoning", "reasoning_text"] {
        if let Some(reasoning) = value.get(field) {
            if let Some(text) = extract_text_content(Some(reasoning)) {
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

fn map_finish_reason(raw: Option<&str>, has_tool_calls: bool) -> FinishReason {
    match raw {
        Some("stop") | Some("end") | None => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some("length") => FinishReason::MaxTokens,
        Some("tool_calls") | Some("function_call") => FinishReason::ToolCalls,
        Some("content_filter") => FinishReason::ContentFilter,
        Some(_) => FinishReason::Unknown,
    }
}

fn map_usage(value: &Value) -> TokenUsage {
    let prompt = value
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .or_else(|| value.get("input_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let completion = value
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .or_else(|| value.get("output_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let total = value.get("total_tokens").and_then(Value::as_u64);
    let cached = value
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| value.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let cache_write = value
        .pointer("/prompt_tokens_details/cache_write_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning = value
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let input = prompt.saturating_sub(cached).saturating_sub(cache_write);
    let derived_total = input + completion + cached + cache_write;
    TokenUsage {
        input_tokens: input,
        output_tokens: completion,
        total_tokens: total.or_else(|| {
            if derived_total > 0 || value.is_object() && !value.as_object().unwrap().is_empty() {
                Some(derived_total)
            } else {
                None
            }
        }),
        cache_read_tokens: cached,
        cache_write_tokens: cache_write,
        reasoning_tokens: reasoning,
    }
}

fn openai_endpoint(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

#[derive(Default)]
struct OpenAiStreamState {
    id: Option<String>,
    model: Option<String>,
    text: String,
    reasoning: String,
    tool_calls: BTreeMap<usize, ToolAccum>,
    finish_reason: Option<FinishReason>,
    raw_finish_reason: Option<String>,
    usage: TokenUsage,
    saw_usage: bool,
    done: bool,
}

#[derive(Default)]
struct ToolAccum {
    id: String,
    name: String,
    arguments_json: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CompatConfig, ProviderKind};
    use crate::error::ProviderErrorCode;
    use crate::types::{
        ChatMessage, GenerationOptions, ReasoningOptions, ToolCall, ToolDefinition,
    };

    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::OpenAiChatCompletions,
            base_url: Some("http://127.0.0.1:9/v1".into()),
            api_key: Some(SecretString::new("sk-test")),
            model: Some("gpt-test".into()),
            compat: CompatConfig {
                openai_max_tokens_field: Some(OpenAiMaxTokensField::MaxCompletionTokens),
                openai_reasoning_field: Some("reasoning_content".into()),
                ..CompatConfig::default()
            },
            defaults: GenerationOptions {
                max_tokens: Some(128),
                ..GenerationOptions::default()
            },
            ..ProviderConfig::default()
        }
    }

    #[test]
    fn request_mapping_covers_messages_tools_params_and_extras() {
        let adapter = OpenAiAdapter;
        let request = ChatRequest {
            messages: vec![
                ChatMessage::system("system prompt"),
                ChatMessage::user("hello"),
                ChatMessage {
                    role: Role::Assistant,
                    content: Some("calling".into()),
                    reasoning: Some("thinking".into()),
                    tool_calls: vec![ToolCall {
                        id: "call_1".into(),
                        name: "click".into(),
                        arguments: json!({"target": "banana.button"}),
                        arguments_json: None,
                    }],
                    ..ChatMessage::assistant("")
                },
                ChatMessage::tool("call_1", None, "ok"),
            ],
            tools: vec![ToolDefinition {
                name: "click".into(),
                description: "Click an element".into(),
                parameters: json!({"type": "object"}),
                strict: Some(false),
            }],
            tool_choice: Some(ToolChoice::Tool("click".into())),
            response_format: Some(ResponseFormat::JsonSchema {
                name: "plan".into(),
                schema: json!({"type": "object"}),
                strict: Some(true),
                description: None,
            }),
            temperature: Some(0.2),
            top_p: Some(0.9),
            max_tokens: Some(256),
            stop: vec!["END".into()],
            reasoning: Some(ReasoningOptions {
                effort: Some("high".into()),
                ..ReasoningOptions::default()
            }),
            headers: BTreeMap::from([("x-request".into(), "req".into())]),
            extra_body: Some(json!({"nested": {"b": 2}, "top_level": true})),
            ..ChatRequest::default()
        };
        let config = ProviderConfig {
            extra_body: Some(json!({"nested": {"a": 1}})),
            headers: BTreeMap::from([("x-config".into(), "cfg".into())]),
            ..config()
        };
        let prepared = adapter
            .build_request(&config, &request, false, config.api_key.as_ref())
            .unwrap();
        assert_eq!(prepared.url, "http://127.0.0.1:9/v1/chat/completions");
        assert_eq!(
            prepared.headers.get("authorization").map(String::as_str),
            Some("Bearer sk-test")
        );
        assert_eq!(
            prepared.headers.get("x-config").map(String::as_str),
            Some("cfg")
        );
        assert_eq!(
            prepared.headers.get("x-request").map(String::as_str),
            Some("req")
        );
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(body["model"], "gpt-test");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"], "hello");
        assert_eq!(body["messages"][2]["reasoning_content"], "thinking");
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["arguments"],
            "{\"target\":\"banana.button\"}"
        );
        assert_eq!(body["messages"][3]["tool_call_id"], "call_1");
        assert_eq!(body["tools"][0]["function"]["name"], "click");
        assert_eq!(body["tool_choice"]["function"]["name"], "click");
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert_eq!(body["temperature"], 0.2);
        assert_eq!(body["top_p"], 0.9);
        assert_eq!(body["max_completion_tokens"], 256);
        assert_eq!(body["stop"][0], "END");
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["nested"]["a"], 1);
        assert_eq!(body["nested"]["b"], 2);
        assert_eq!(body["top_level"], true);
    }

    #[test]
    fn response_mapping_extracts_reasoning_tool_calls_and_cache_usage() {
        let adapter = OpenAiAdapter;
        let body = json!({
            "id": "chatcmpl-1",
            "model": "gpt-test",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "hello",
                    "reasoning_content": "because",
                    "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "click", "arguments": "{\"target\":\"banana.button\"}"}}]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 20,
                "total_tokens": 120,
                "prompt_tokens_details": {"cached_tokens": 30},
                "completion_tokens_details": {"reasoning_tokens": 5}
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
        assert_eq!(response.reasoning.as_deref(), Some("because"));
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].name, "click");
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
        assert_eq!(response.usage.input_tokens, 70);
        assert_eq!(response.usage.cache_read_tokens, 30);
        assert_eq!(response.usage.reasoning_tokens, 5);
        assert_eq!(response.usage.total_tokens, Some(120));
    }

    #[test]
    fn default_max_tokens_field_is_max_tokens() {
        let adapter = OpenAiAdapter;
        let config = ProviderConfig {
            kind: ProviderKind::OpenAiChatCompletions,
            base_url: Some("http://127.0.0.1:9/v1".into()),
            api_key: Some(SecretString::new("sk-test")),
            model: Some("gpt-test".into()),
            ..ProviderConfig::default()
        };
        let request = ChatRequest {
            messages: vec![ChatMessage::user("hi")],
            max_tokens: Some(64),
            ..ChatRequest::default()
        };
        let prepared = adapter
            .build_request(&config, &request, false, config.api_key.as_ref())
            .unwrap();
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(body["max_tokens"], 64);
        assert!(body.get("max_completion_tokens").is_none());
    }

    #[test]
    fn error_mapping_reads_openai_error_shape() {
        let mut headers = BTreeMap::new();
        headers.insert("retry-after".into(), "1".into());
        headers.insert("x-request-id".into(), "req-9".into());
        let error = OpenAiAdapter.parse_error(
            429,
            &headers,
            br#"{"error":{"message":"rate limited","type":"rate_limit_error"}}"#,
        );
        assert_eq!(error.code, ProviderErrorCode::RateLimit);
        assert_eq!(error.status, Some(429));
        assert_eq!(error.retry_after_ms, Some(1000));
        assert_eq!(error.request_id.as_deref(), Some("req-9"));
    }
}

#[cfg(test)]
mod image_payload_tests {
    use super::*;
    use crate::config::{ProviderConfig, ProviderKind, SecretString};
    use crate::types::{ChatMessage, ImagePart};
    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::OpenAiChatCompletions,
            base_url: Some("http://127.0.0.1:9/v1".into()),
            api_key: Some(SecretString::new("sk-test")),
            model: Some("gpt-vision".into()),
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
    fn sends_image_part_as_data_uri_and_omits_bytes_from_messages() {
        let adapter = OpenAiAdapter;
        let cfg = config();
        let prepared = adapter
            .build_request(&cfg, &image_request(), false, cfg.api_key.as_ref())
            .unwrap();
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(
            content[1]["image_url"]["url"],
            "data:image/png;base64,AQIDBA=="
        );
        let wire = serde_json::to_string(&image_request()).unwrap();
        assert!(!wire.contains("AQIDBA=="));
        assert!(!wire.contains("1,2,3,4"));
        let mut no_vision = config();
        no_vision.model_capabilities.insert(
            "gpt-vision".into(),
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
