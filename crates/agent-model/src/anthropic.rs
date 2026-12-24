use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::config::{AnthropicThinkingMode, ProviderConfig, SecretString};
use crate::error::{
    classify_status, classify_text, http_error, truncate_text, ProviderError, ProviderErrorCode,
};
use crate::http::{HttpRawResponse, HttpStreamBody, HttpStreamResponse, PreparedRequest};
use crate::provider::WireAdapter;
use crate::sse::{parse_sse_json, read_sse_events};
use crate::types::{
    CancelToken, ChatRequest, ChatResponse, ContentBlock, FinishReason, StreamEvent, TokenUsage,
    ToolChoice,
};
use crate::wire::{
    append_json_instruction, error_from_value, has_header, join_system_messages, merge_extra_body,
    merge_headers, parse_tool_arguments, parse_tool_arguments_value, resolve_model,
};

const PROVIDER: &str = "anthropic_messages";
const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 4096;

pub(crate) struct AnthropicAdapter;

impl WireAdapter for AnthropicAdapter {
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
            (
                "anthropic-version".to_string(),
                config
                    .compat
                    .anthropic_version
                    .clone()
                    .unwrap_or_else(|| DEFAULT_ANTHROPIC_VERSION.to_string()),
            ),
        ];
        if let Some(key) = api_key {
            if !key.is_empty() {
                defaults.push(("x-api-key".to_string(), key.expose().to_string()));
            }
        }
        if !config.compat.anthropic_beta.is_empty() {
            defaults.push((
                "anthropic-beta".to_string(),
                config.compat.anthropic_beta.join(","),
            ));
        }
        let headers = merge_headers(defaults, config, request);
        if !has_header(&headers, &["x-api-key", "authorization"]) {
            return Err(ProviderError::missing_credential(
                PROVIDER,
                config.api_key_env.as_deref(),
            ));
        }

        let generation = config.defaults.resolve(request);
        let system = append_json_instruction(
            join_system_messages(&request.messages),
            request.response_format.as_ref(),
        );
        let mut messages: Vec<Value> = Vec::new();
        for message in &request.messages {
            match message.role {
                crate::types::Role::System => {}
                crate::types::Role::User => {
                    let text = message.content.clone().unwrap_or_default();
                    let mut blocks = Vec::new();
                    if !text.is_empty() {
                        blocks.push(json!({"type": "text", "text": text}));
                    }
                    for image in &message.images {
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": image.mime,
                                "data": crate::wire::image_base64(image)?,
                            },
                        }));
                    }
                    if !blocks.is_empty() {
                        push_message(&mut messages, "user", blocks);
                    }
                }
                crate::types::Role::Assistant => {
                    let mut blocks = Vec::new();
                    let text = message.content.clone().unwrap_or_default();
                    if !text.is_empty() {
                        blocks.push(json!({"type": "text", "text": text}));
                    }
                    if let Some(reasoning) = message.reasoning.as_deref() {
                        if !reasoning.is_empty() {
                            if let Some(signature) = message
                                .reasoning_signature
                                .as_deref()
                                .filter(|signature| !signature.is_empty())
                            {
                                blocks.push(json!({
                                    "type": "thinking",
                                    "thinking": reasoning,
                                    "signature": signature,
                                }));
                            }
                        }
                    }
                    for call in &message.tool_calls {
                        let input = if call.arguments.is_object() {
                            call.arguments.clone()
                        } else if call.arguments.is_null() {
                            json!({})
                        } else {
                            return Err(ProviderError::invalid_request(format!(
                                "tool call \"{}\" arguments must be a JSON object",
                                call.name
                            )));
                        };
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": call.id,
                            "name": call.name,
                            "input": input,
                        }));
                    }
                    if !blocks.is_empty() {
                        push_message(&mut messages, "assistant", blocks);
                    }
                }
                crate::types::Role::Tool => {
                    let tool_use_id = message.tool_call_id.clone().ok_or_else(|| {
                        ProviderError::invalid_request("tool message requires tool_call_id")
                    })?;
                    let mut block = Map::new();
                    block.insert("type".into(), json!("tool_result"));
                    block.insert("tool_use_id".into(), json!(tool_use_id));
                    block.insert(
                        "content".into(),
                        json!(message.content.clone().unwrap_or_default()),
                    );
                    if message.is_error == Some(true) {
                        block.insert("is_error".into(), json!(true));
                    }
                    push_message(&mut messages, "user", vec![Value::Object(block)]);
                }
            }
        }
        if messages.is_empty() {
            return Err(ProviderError::invalid_request(
                "Anthropic Messages requires at least one non-system message",
            ));
        }

        let mut body = Map::new();
        body.insert("model".into(), json!(model));
        body.insert("messages".into(), Value::Array(messages));
        body.insert(
            "max_tokens".into(),
            json!(generation.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS)),
        );
        body.insert("stream".into(), json!(stream));
        if !system.is_empty() {
            body.insert("system".into(), json!(system));
        }
        let thinking_requested = generation
            .reasoning
            .as_ref()
            .map(|reasoning| {
                reasoning.enabled != Some(false)
                    && (reasoning.enabled == Some(true)
                        || reasoning.budget_tokens.is_some()
                        || reasoning.effort.is_some())
            })
            .unwrap_or(false);
        if let Some(temperature) = generation.temperature {
            if !thinking_requested {
                body.insert("temperature".into(), json!(temperature));
            }
        }
        if let Some(top_p) = generation.top_p {
            body.insert("top_p".into(), json!(top_p));
        }
        if let Some(top_k) = generation.top_k {
            body.insert("top_k".into(), json!(top_k));
        }
        if !generation.stop.is_empty() {
            body.insert("stop_sequences".into(), json!(generation.stop));
        }
        if !request.tools.is_empty() {
            let tools = request
                .tools
                .iter()
                .map(|tool| {
                    let mut object = Map::new();
                    object.insert("name".into(), json!(tool.name));
                    if !tool.description.is_empty() {
                        object.insert("description".into(), json!(tool.description));
                    }
                    object.insert("input_schema".into(), tool.parameters.clone());
                    if let Some(strict) = tool.strict {
                        object.insert("strict".into(), json!(strict));
                    }
                    Value::Object(object)
                })
                .collect::<Vec<_>>();
            body.insert("tools".into(), Value::Array(tools));
        }
        if let Some(choice) = &request.tool_choice {
            body.insert(
                "tool_choice".into(),
                match choice {
                    ToolChoice::Auto => json!({"type": "auto"}),
                    ToolChoice::None => json!({"type": "none"}),
                    ToolChoice::Required => json!({"type": "any"}),
                    ToolChoice::Tool(name) => json!({"type": "tool", "name": name}),
                },
            );
        }
        if let Some(reasoning) = &generation.reasoning {
            if reasoning.enabled == Some(false) {
                body.insert("thinking".into(), json!({"type": "disabled"}));
            } else if thinking_requested {
                let mode = config.compat.anthropic_thinking_mode.unwrap_or_default();
                let thinking = match mode {
                    AnthropicThinkingMode::Adaptive => json!({"type": "adaptive"}),
                    AnthropicThinkingMode::Enabled => json!({
                        "type": "enabled",
                        "budget_tokens": reasoning.budget_tokens.unwrap_or(1024),
                    }),
                    AnthropicThinkingMode::Minimal => {
                        let mut object = Map::new();
                        object.insert("type".into(), json!("enabled"));
                        if let Some(budget) = reasoning.budget_tokens {
                            object.insert("budget_tokens".into(), json!(budget));
                        }
                        Value::Object(object)
                    }
                };
                body.insert("thinking".into(), thinking);
                if let Some(effort) = &reasoning.effort {
                    body.insert("output_config".into(), json!({"effort": effort}));
                }
            }
        }
        let body = merge_extra_body(Value::Object(body), config, request)?;
        let bytes = serde_json::to_vec(&body).map_err(|error| {
            ProviderError::invalid_request(format!("failed to encode request body: {error}"))
        })?;
        let base = config.base_url_or_default()?;
        Ok(PreparedRequest {
            url: anthropic_endpoint(&base),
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
        if value.get("content").is_none() && value.get("error").is_some() {
            return Err(error_from_value(PROVIDER, &value));
        }
        let id = value.get("id").and_then(Value::as_str).map(str::to_string);
        let model = value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut blocks = Vec::new();
        if let Some(content) = value.get("content").and_then(Value::as_array) {
            for block in content {
                match block.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text" => {
                        let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                        if !text.is_empty() {
                            blocks.push(ContentBlock::Text {
                                text: text.to_string(),
                            });
                        }
                    }
                    "thinking" => {
                        let text = block.get("thinking").and_then(Value::as_str).unwrap_or("");
                        let signature = block
                            .get("signature")
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                            .map(str::to_string);
                        if !text.is_empty() || signature.is_some() {
                            blocks.push(ContentBlock::Reasoning {
                                text: text.to_string(),
                                signature,
                            });
                        }
                    }
                    "redacted_thinking" => {
                        let data = block
                            .get("data")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        blocks.push(ContentBlock::Reasoning {
                            text: "[Reasoning redacted]".into(),
                            signature: data,
                        });
                    }
                    "tool_use" => {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                            .ok_or_else(|| {
                                ProviderError::malformed_response(
                                    PROVIDER,
                                    "tool_use block is missing id",
                                )
                            })?
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                            .ok_or_else(|| {
                                ProviderError::malformed_response(
                                    PROVIDER,
                                    "tool_use block is missing name",
                                )
                            })?
                            .to_string();
                        let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                        let (arguments, arguments_json) =
                            parse_tool_arguments_value(&name, &input)?;
                        blocks.push(ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                            arguments_json,
                        });
                    }
                    other => {
                        return Err(ProviderError::new(
                            ProviderErrorCode::UnsupportedContent,
                            format!("Anthropic response block type \"{other}\" is unsupported"),
                        )
                        .with_provider(PROVIDER));
                    }
                }
            }
        }
        let raw_finish = value
            .get("stop_reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        if raw_finish.as_deref() == Some("refusal") {
            return Err(ProviderError::new(
                ProviderErrorCode::ContentRefused,
                "Anthropic stopped with refusal",
            )
            .with_provider(PROVIDER));
        }
        let has_tool_calls = blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolCall { .. }));
        let finish_reason = map_stop_reason(raw_finish.as_deref(), has_tool_calls);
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
        let mut state = AnthropicStreamState::default();
        read_sse_events(reader.as_mut(), cancel, PROVIDER, |event| {
            let data = event.data.trim();
            if data.is_empty() {
                return Ok(());
            }
            let value = match parse_sse_json(&event, PROVIDER)? {
                Some(value) => value,
                None => return Ok(()),
            };
            let kind = event
                .event
                .as_deref()
                .or_else(|| value.get("type").and_then(Value::as_str))
                .unwrap_or("");
            if !state.started && !matches!(kind, "message_start" | "ping" | "error") {
                return Err(ProviderError::malformed_response(
                    PROVIDER,
                    "stream event precedes message_start",
                ));
            }
            match kind {
                "message_start" => {
                    state.started = true;
                    if let Some(message) = value.get("message") {
                        state.id = message
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        state.model = message
                            .get("model")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        if let Some(usage) = message.get("usage") {
                            update_usage(&mut state.usage, usage);
                            state.saw_usage = true;
                        }
                    }
                }
                "content_block_start" => {
                    let index = value.get("index").and_then(Value::as_u64).ok_or_else(|| {
                        ProviderError::malformed_response(
                            PROVIDER,
                            "content_block_start is missing index",
                        )
                    })? as usize;
                    let content_block = value.get("content_block").ok_or_else(|| {
                        ProviderError::malformed_response(
                            PROVIDER,
                            "content_block_start is missing content_block",
                        )
                    })?;
                    let block_type = content_block
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let block = match block_type {
                        "text" => {
                            let text = content_block
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            if !text.is_empty() {
                                sink(StreamEvent::TextDelta {
                                    index,
                                    text: text.clone(),
                                })?;
                            }
                            AnthropicStreamBlock::Text { text }
                        }
                        "thinking" => {
                            let text = content_block
                                .get("thinking")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let signature = content_block
                                .get("signature")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            if !text.is_empty() {
                                sink(StreamEvent::ReasoningDelta {
                                    index,
                                    text: text.clone(),
                                })?;
                            }
                            AnthropicStreamBlock::Reasoning { text, signature }
                        }
                        "redacted_thinking" => {
                            let signature = content_block
                                .get("data")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            sink(StreamEvent::ReasoningDelta {
                                index,
                                text: "[Reasoning redacted]".into(),
                            })?;
                            AnthropicStreamBlock::Reasoning {
                                text: "[Reasoning redacted]".into(),
                                signature,
                            }
                        }
                        "tool_use" => {
                            let id = content_block
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|value| !value.is_empty())
                                .ok_or_else(|| {
                                    ProviderError::malformed_response(
                                        PROVIDER,
                                        "tool_use block is missing id",
                                    )
                                })?
                                .to_string();
                            let name = content_block
                                .get("name")
                                .and_then(Value::as_str)
                                .filter(|value| !value.is_empty())
                                .ok_or_else(|| {
                                    ProviderError::malformed_response(
                                        PROVIDER,
                                        "tool_use block is missing name",
                                    )
                                })?
                                .to_string();
                            let initial_input = content_block
                                .get("input")
                                .cloned()
                                .unwrap_or_else(|| json!({}));
                            sink(StreamEvent::ToolCallDelta {
                                index,
                                id: Some(id.clone()),
                                name: Some(name.clone()),
                                arguments_delta: String::new(),
                            })?;
                            AnthropicStreamBlock::ToolUse {
                                id,
                                name,
                                initial_input,
                                arguments_json: String::new(),
                                saw_delta: false,
                            }
                        }
                        other => {
                            return Err(ProviderError::new(
                                ProviderErrorCode::UnsupportedContent,
                                format!("Anthropic stream block type \"{other}\" is unsupported"),
                            )
                            .with_provider(PROVIDER));
                        }
                    };
                    if state.blocks.insert(index, block).is_some() {
                        return Err(ProviderError::malformed_response(
                            PROVIDER,
                            "duplicate content block index",
                        ));
                    }
                    state.order.push(index);
                }
                "content_block_delta" => {
                    let index = value.get("index").and_then(Value::as_u64).ok_or_else(|| {
                        ProviderError::malformed_response(
                            PROVIDER,
                            "content_block_delta is missing index",
                        )
                    })? as usize;
                    let delta = value.get("delta").ok_or_else(|| {
                        ProviderError::malformed_response(
                            PROVIDER,
                            "content_block_delta is missing delta",
                        )
                    })?;
                    let block = state.blocks.get_mut(&index).ok_or_else(|| {
                        ProviderError::malformed_response(
                            PROVIDER,
                            "delta references unknown content block",
                        )
                    })?;
                    match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text_delta" => {
                            let text = delta
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            match block {
                                AnthropicStreamBlock::Text { text: current } => {
                                    current.push_str(&text);
                                    sink(StreamEvent::TextDelta { index, text })?;
                                }
                                _ => {
                                    return Err(ProviderError::malformed_response(
                                        PROVIDER,
                                        "text_delta for non-text block",
                                    ))
                                }
                            }
                        }
                        "thinking_delta" => {
                            let text = delta
                                .get("thinking")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            match block {
                                AnthropicStreamBlock::Reasoning { text: current, .. } => {
                                    current.push_str(&text);
                                    sink(StreamEvent::ReasoningDelta { index, text })?;
                                }
                                _ => {
                                    return Err(ProviderError::malformed_response(
                                        PROVIDER,
                                        "thinking_delta for non-thinking block",
                                    ))
                                }
                            }
                        }
                        "signature_delta" => {
                            let signature =
                                delta.get("signature").and_then(Value::as_str).unwrap_or("");
                            match block {
                                AnthropicStreamBlock::Reasoning {
                                    signature: current, ..
                                } => current.push_str(signature),
                                _ => {
                                    return Err(ProviderError::malformed_response(
                                        PROVIDER,
                                        "signature_delta for non-thinking block",
                                    ))
                                }
                            }
                        }
                        "input_json_delta" => {
                            let partial = delta
                                .get("partial_json")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            match block {
                                AnthropicStreamBlock::ToolUse {
                                    arguments_json,
                                    saw_delta,
                                    ..
                                } => {
                                    *saw_delta = true;
                                    arguments_json.push_str(&partial);
                                    sink(StreamEvent::ToolCallDelta {
                                        index,
                                        id: None,
                                        name: None,
                                        arguments_delta: partial,
                                    })?;
                                }
                                _ => {
                                    return Err(ProviderError::malformed_response(
                                        PROVIDER,
                                        "input_json_delta for non-tool block",
                                    ))
                                }
                            }
                        }
                        other => {
                            return Err(ProviderError::malformed_response(
                                PROVIDER,
                                format!("unsupported Anthropic delta type \"{other}\""),
                            ));
                        }
                    }
                }
                "content_block_stop" | "ping" => {}
                "message_delta" => {
                    if let Some(delta) = value.get("delta") {
                        if let Some(stop_reason) = delta.get("stop_reason").and_then(Value::as_str)
                        {
                            state.raw_finish_reason = Some(stop_reason.to_string());
                            state.finish_reason = Some(map_stop_reason(
                                Some(stop_reason),
                                state.blocks.values().any(|block| {
                                    matches!(block, AnthropicStreamBlock::ToolUse { .. })
                                }),
                            ));
                            if stop_reason == "refusal" {
                                state.refused = true;
                            }
                        }
                    }
                    if let Some(usage) = value.get("usage") {
                        update_usage(&mut state.usage, usage);
                        state.saw_usage = true;
                    }
                }
                "message_stop" => {
                    state.done = true;
                }
                "error" => {
                    let (message, detail) = anthropic_stream_error(&value);
                    let mut code = classify_text(&detail);
                    if code == ProviderErrorCode::Unknown {
                        code = classify_status(500, &detail);
                    }
                    return Err(ProviderError::new(code, message).with_provider(PROVIDER));
                }
                _ => {}
            }
            Ok(())
        })?;
        if cancel.is_cancelled() {
            return Err(ProviderError::cancelled().with_provider(PROVIDER));
        }
        if !state.done {
            return Err(ProviderError::stream_closed(
                PROVIDER,
                "stream ended before message_stop",
            ));
        }
        if state.refused {
            return Err(ProviderError::new(
                ProviderErrorCode::ContentRefused,
                "Anthropic stopped with refusal",
            )
            .with_provider(PROVIDER));
        }
        if state.finish_reason.is_none() {
            return Err(ProviderError::stream_closed(
                PROVIDER,
                "stream ended without stop_reason",
            ));
        }
        let mut blocks = Vec::new();
        let mut has_tool_calls = false;
        for index in state.order {
            let Some(block) = state.blocks.remove(&index) else {
                continue;
            };
            match block {
                AnthropicStreamBlock::Text { text } => {
                    if !text.is_empty() {
                        blocks.push(ContentBlock::Text { text });
                    }
                }
                AnthropicStreamBlock::Reasoning { text, signature } => {
                    if !text.is_empty() || !signature.is_empty() {
                        blocks.push(ContentBlock::Reasoning {
                            text,
                            signature: if signature.is_empty() {
                                None
                            } else {
                                Some(signature)
                            },
                        });
                    }
                }
                AnthropicStreamBlock::ToolUse {
                    id,
                    name,
                    initial_input,
                    arguments_json,
                    saw_delta,
                } => {
                    let (arguments, arguments_json) = if saw_delta {
                        parse_tool_arguments(&name, &arguments_json)?
                    } else {
                        parse_tool_arguments_value(&name, &initial_input)?
                    };
                    has_tool_calls = true;
                    blocks.push(ContentBlock::ToolCall {
                        id,
                        name,
                        arguments,
                        arguments_json,
                    });
                }
            }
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

fn push_message(messages: &mut Vec<Value>, role: &str, mut blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    let can_merge = messages
        .last()
        .and_then(|message| message.get("role"))
        .and_then(Value::as_str)
        == Some(role);
    if can_merge {
        if let Some(last) = messages.last_mut() {
            if let Some(Value::Array(content)) = last.get_mut("content") {
                content.append(&mut blocks);
                return;
            }
        }
    }
    messages.push(json!({"role": role, "content": Value::Array(blocks)}));
}

fn anthropic_endpoint(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/messages") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    }
}

fn map_stop_reason(raw: Option<&str>, has_tool_calls: bool) -> FinishReason {
    match raw {
        Some("end_turn") | Some("stop_sequence") | Some("pause_turn") | None => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some("max_tokens") => FinishReason::MaxTokens,
        Some("tool_use") => FinishReason::ToolCalls,
        Some("refusal") => FinishReason::ContentFilter,
        Some(_) => FinishReason::Unknown,
    }
}

fn update_usage(usage: &mut TokenUsage, value: &Value) {
    if let Some(input) = value.get("input_tokens").and_then(Value::as_u64) {
        usage.input_tokens = input;
    }
    if let Some(output) = value.get("output_tokens").and_then(Value::as_u64) {
        usage.output_tokens = output;
    }
    if let Some(cache_read) = value.get("cache_read_input_tokens").and_then(Value::as_u64) {
        usage.cache_read_tokens = cache_read;
    }
    if let Some(cache_write) = value
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
    {
        usage.cache_write_tokens = cache_write;
    }
    usage.total_tokens = Some(
        usage.input_tokens
            + usage.output_tokens
            + usage.cache_read_tokens
            + usage.cache_write_tokens,
    );
}

fn map_usage(value: &Value) -> TokenUsage {
    let mut usage = TokenUsage::default();
    update_usage(&mut usage, value);
    usage
}

fn anthropic_stream_error(value: &Value) -> (String, String) {
    let mut message = value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .or_else(|| value.get("message").and_then(Value::as_str))
        .unwrap_or("Anthropic stream error")
        .to_string();
    let mut detail = message.clone();
    if let Some(error_type) = value
        .get("error")
        .and_then(|error| error.get("type"))
        .and_then(Value::as_str)
    {
        detail.push(' ');
        detail.push_str(error_type);
    }
    if message.is_empty() {
        message = "Anthropic stream error".into();
    }
    detail.push(' ');
    detail.push_str(&truncate_text(&value.to_string(), 300));
    (message, detail)
}

#[derive(Default)]
struct AnthropicStreamState {
    id: Option<String>,
    model: Option<String>,
    blocks: BTreeMap<usize, AnthropicStreamBlock>,
    order: Vec<usize>,
    finish_reason: Option<FinishReason>,
    raw_finish_reason: Option<String>,
    usage: TokenUsage,
    saw_usage: bool,
    started: bool,
    done: bool,
    refused: bool,
}

enum AnthropicStreamBlock {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
        initial_input: Value,
        arguments_json: String,
        saw_delta: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CompatConfig, ProviderKind};
    use crate::types::{ChatMessage, ReasoningOptions, ToolCall, ToolDefinition};

    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::AnthropicMessages,
            base_url: Some("http://127.0.0.1:9".into()),
            api_key: Some(SecretString::new("sk-ant-test")),
            model: Some("claude-test".into()),
            compat: CompatConfig {
                anthropic_beta: vec!["beta-a".into(), "beta-b".into()],
                ..CompatConfig::default()
            },
            ..ProviderConfig::default()
        }
    }

    #[test]
    fn request_mapping_covers_system_thinking_tools_and_params() {
        let adapter = AnthropicAdapter;
        let request = ChatRequest {
            messages: vec![
                ChatMessage::system("system prompt"),
                ChatMessage::user("hello"),
                ChatMessage {
                    role: crate::types::Role::Assistant,
                    content: Some("calling".into()),
                    reasoning: Some("thinking".into()),
                    reasoning_signature: Some("sig-1".into()),
                    tool_calls: vec![ToolCall {
                        id: "toolu_1".into(),
                        name: "click".into(),
                        arguments: json!({"target": "banana.button"}),
                        arguments_json: None,
                    }],
                    ..ChatMessage::assistant("")
                },
                ChatMessage::tool("toolu_1", None, "ok"),
            ],
            tools: vec![ToolDefinition {
                name: "click".into(),
                description: "Click".into(),
                parameters: json!({"type": "object"}),
                strict: None,
            }],
            tool_choice: Some(ToolChoice::Tool("click".into())),
            response_format: Some(crate::types::ResponseFormat::JsonSchema {
                name: "plan".into(),
                schema: json!({"type": "object"}),
                strict: None,
                description: None,
            }),
            temperature: Some(0.3),
            top_p: Some(0.8),
            top_k: Some(20),
            max_tokens: Some(512),
            stop: vec!["STOP".into()],
            reasoning: Some(ReasoningOptions {
                enabled: Some(true),
                effort: Some("high".into()),
                budget_tokens: Some(2048),
                include_thoughts: None,
            }),
            headers: BTreeMap::from([("x-request".into(), "req".into())]),
            extra_body: Some(json!({"metadata": {"user_id": "u1"}})),
            ..ChatRequest::default()
        };
        let prepared = adapter
            .build_request(&config(), &request, false, config().api_key.as_ref())
            .unwrap();
        assert_eq!(prepared.url, "http://127.0.0.1:9/v1/messages");
        assert_eq!(
            prepared.headers.get("x-api-key").map(String::as_str),
            Some("sk-ant-test")
        );
        assert_eq!(
            prepared
                .headers
                .get("anthropic-version")
                .map(String::as_str),
            Some(DEFAULT_ANTHROPIC_VERSION)
        );
        assert_eq!(
            prepared.headers.get("anthropic-beta").map(String::as_str),
            Some("beta-a,beta-b")
        );
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(body["model"], "claude-test");
        assert_eq!(body["max_tokens"], 512);
        assert!(body["system"].as_str().unwrap().contains("system prompt"));
        assert!(body["system"].as_str().unwrap().contains("JSON Schema"));
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][1]["role"], "assistant");
        assert_eq!(body["messages"][1]["content"][1]["type"], "thinking");
        assert_eq!(body["messages"][1]["content"][1]["signature"], "sig-1");
        assert_eq!(body["messages"][1]["content"][2]["type"], "tool_use");
        assert_eq!(body["messages"][2]["role"], "user");
        assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "toolu_1");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(body["tool_choice"]["type"], "tool");
        assert_eq!(body["tool_choice"]["name"], "click");
        assert!(body.get("temperature").is_none());
        assert_eq!(body["top_p"], 0.8);
        assert_eq!(body["top_k"], 20);
        assert_eq!(body["stop_sequences"][0], "STOP");
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["thinking"]["budget_tokens"], 2048);
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["metadata"]["user_id"], "u1");
    }

    #[test]
    fn temperature_is_forwarded_when_thinking_is_disabled() {
        let adapter = AnthropicAdapter;
        let request = ChatRequest {
            messages: vec![ChatMessage::user("hello")],
            temperature: Some(0.3),
            ..ChatRequest::default()
        };
        let cfg = config();
        let prepared = adapter
            .build_request(&cfg, &request, false, cfg.api_key.as_ref())
            .unwrap();
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(body["temperature"], 0.3);
        assert!(body.get("thinking").is_none());
    }

    #[test]
    fn response_mapping_extracts_blocks_and_cache_usage() {
        let adapter = AnthropicAdapter;
        let body = json!({
            "id": "msg_1",
            "model": "claude-test",
            "content": [
                {"type": "thinking", "thinking": "hmm", "signature": "sig"},
                {"type": "text", "text": "hello"},
                {"type": "tool_use", "id": "toolu_1", "name": "click", "input": {"target": "banana.button"}}
            ],
            "stop_reason": "tool_use",
            "usage": {
                "input_tokens": 50,
                "output_tokens": 10,
                "cache_read_input_tokens": 5,
                "cache_creation_input_tokens": 2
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
        assert_eq!(response.reasoning.as_deref(), Some("hmm"));
        assert_eq!(response.tool_calls[0].name, "click");
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
        assert_eq!(response.usage.input_tokens, 50);
        assert_eq!(response.usage.output_tokens, 10);
        assert_eq!(response.usage.cache_read_tokens, 5);
        assert_eq!(response.usage.cache_write_tokens, 2);
        assert_eq!(response.usage.total_tokens, Some(67));
    }

    #[test]
    fn stream_mapping_handles_anthropic_events() {
        let adapter = AnthropicAdapter;
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-test\",\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        let mut events = Vec::new();
        let response = adapter
            .parse_stream(
                HttpStreamResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: HttpStreamBody::Reader(Box::new(std::io::Cursor::new(
                        sse.as_bytes().to_vec(),
                    ))),
                },
                &CancelToken::new(),
                &mut |event| {
                    events.push(event);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(response.content, "hi");
        assert_eq!(response.finish_reason, FinishReason::Stop);
        assert_eq!(response.usage.input_tokens, 3);
        assert_eq!(response.usage.output_tokens, 2);
        assert!(events
            .iter()
            .any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "hi")));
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
            kind: ProviderKind::AnthropicMessages,
            base_url: Some("http://127.0.0.1:9".into()),
            api_key: Some(SecretString::new("sk-ant-test")),
            model: Some("claude-vision".into()),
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
    fn sends_base64_image_block_and_rejects_non_vision_configuration() {
        let adapter = AnthropicAdapter;
        let cfg = config();
        let prepared = adapter
            .build_request(&cfg, &image_request(), false, cfg.api_key.as_ref())
            .unwrap();
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        let blocks = &body["messages"][0]["content"];
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["source"]["type"], "base64");
        assert_eq!(blocks[1]["source"]["media_type"], "image/png");
        assert_eq!(blocks[1]["source"]["data"], "AQIDBA==");
        let mut no_vision = config();
        no_vision.model_capabilities.insert(
            "claude-vision".into(),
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
