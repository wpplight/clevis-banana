use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::config::{ProviderConfig, SecretString};
use crate::error::{classify_text, http_error, truncate_text, ProviderError, ProviderErrorCode};
use crate::http::{HttpRawResponse, HttpStreamBody, HttpStreamResponse, PreparedRequest};
use crate::provider::WireAdapter;
use crate::sse::{parse_sse_json, read_sse_events};
use crate::types::{
    CancelToken, ChatRequest, ChatResponse, ContentBlock, FinishReason, ResponseFormat, Role,
    StreamEvent, TokenUsage, ToolChoice,
};
use crate::wire::{
    error_from_value, has_header, merge_extra_body, merge_headers, parse_tool_arguments,
    resolve_model, tool_arguments_string,
};

const PROVIDER: &str = "openai_responses";

pub(crate) struct OpenAiResponsesAdapter;

impl WireAdapter for OpenAiResponsesAdapter {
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
        let mut input = Vec::new();
        for (message_index, message) in request.messages.iter().enumerate() {
            match message.role {
                Role::System => {
                    let text = message.content.clone().unwrap_or_default();
                    if !text.is_empty() {
                        let role = if config.compat.openai_developer_role.unwrap_or(false) {
                            "developer"
                        } else {
                            "system"
                        };
                        input.push(json!({"role": role, "content": text}));
                    }
                }
                Role::User => {
                    let text = message.content.clone().unwrap_or_default();
                    if !text.is_empty() || !message.images.is_empty() {
                        let mut parts = Vec::new();
                        if !text.is_empty() {
                            parts.push(json!({"type": "input_text", "text": text}));
                        }
                        for image in &message.images {
                            parts.push(json!({
                                "type": "input_image",
                                "image_url": crate::wire::image_data_uri(image)?,
                            }));
                        }
                        input.push(json!({"role": "user", "content": parts}));
                    }
                }
                Role::Assistant => {
                    if let Some(signature) = message.reasoning_signature.as_deref() {
                        if let Ok(Value::Object(item)) = serde_json::from_str::<Value>(signature) {
                            if item.get("type").and_then(Value::as_str).is_some() {
                                input.push(Value::Object(item));
                            }
                        }
                    }
                    let text = message.content.clone().unwrap_or_default();
                    if !text.is_empty() {
                        let id = format!("msg_banana_{message_index}_0");
                        input.push(json!({
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "output_text", "text": text, "annotations": []}],
                            "status": "completed",
                            "id": id
                        }));
                    }
                    for call in &message.tool_calls {
                        input.push(json!({
                            "type": "function_call",
                            "call_id": call.id,
                            "name": call.name,
                            "arguments": tool_arguments_string(call),
                            "status": "completed"
                        }));
                    }
                }
                Role::Tool => {
                    let call_id = message.tool_call_id.clone().ok_or_else(|| {
                        ProviderError::invalid_request("tool message requires tool_call_id")
                    })?;
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": message.content.clone().unwrap_or_default()
                    }));
                }
            }
        }

        let mut body = Map::new();
        body.insert("model".into(), json!(model));
        body.insert("input".into(), Value::Array(input));
        body.insert("stream".into(), json!(stream));
        body.insert("store".into(), json!(false));
        if let Some(max_tokens) = generation.max_tokens {
            body.insert("max_output_tokens".into(), json!(max_tokens));
        }
        if let Some(temperature) = generation.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
        if let Some(top_p) = generation.top_p {
            body.insert("top_p".into(), json!(top_p));
        }
        if config.compat.openai_responses_send_stop.unwrap_or(false) && !generation.stop.is_empty()
        {
            body.insert("stop".into(), json!(generation.stop));
        }
        if !request.tools.is_empty() {
            let tools = request
                .tools
                .iter()
                .map(|tool| {
                    let mut object = Map::new();
                    object.insert("type".into(), json!("function"));
                    object.insert("name".into(), json!(tool.name));
                    if !tool.description.is_empty() {
                        object.insert("description".into(), json!(tool.description));
                    }
                    object.insert("parameters".into(), tool.parameters.clone());
                    object.insert("strict".into(), json!(tool.strict.unwrap_or(false)));
                    Value::Object(object)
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
                        json!({"type": "function", "name": name})
                    }
                },
            );
        }
        if let Some(format) = &request.response_format {
            match format {
                ResponseFormat::Text => {}
                ResponseFormat::JsonObject => {
                    body.insert("text".into(), json!({"format": {"type": "json_object"}}));
                }
                ResponseFormat::JsonSchema {
                    name,
                    schema,
                    strict,
                    description,
                } => {
                    let mut format_object = Map::new();
                    format_object.insert("type".into(), json!("json_schema"));
                    format_object.insert("name".into(), json!(name));
                    format_object.insert("schema".into(), schema.clone());
                    if let Some(strict) = strict {
                        format_object.insert("strict".into(), json!(strict));
                    }
                    if let Some(description) = description {
                        format_object.insert("description".into(), json!(description));
                    }
                    body.insert(
                        "text".into(),
                        json!({"format": Value::Object(format_object)}),
                    );
                }
            }
        }
        if let Some(reasoning) = &generation.reasoning {
            if reasoning.enabled == Some(false) {
                body.insert("reasoning".into(), json!({"effort": "none"}));
            } else if let Some(effort) = &reasoning.effort {
                body.insert(
                    "reasoning".into(),
                    json!({"effort": effort, "summary": "auto"}),
                );
                body.insert("include".into(), json!(["reasoning.encrypted_content"]));
            } else if reasoning.enabled == Some(true) {
                body.insert(
                    "reasoning".into(),
                    json!({"effort": "medium", "summary": "auto"}),
                );
                body.insert("include".into(), json!(["reasoning.encrypted_content"]));
            } else if reasoning.budget_tokens.is_some() {
                return Err(ProviderError::new(
                    ProviderErrorCode::UnsupportedOption,
                    "OpenAI Responses does not support reasoning budget_tokens; use reasoning effort or extra_body",
                )
                .with_provider(PROVIDER));
            }
        }
        let body = merge_extra_body(Value::Object(body), config, request)?;
        let bytes = serde_json::to_vec(&body).map_err(|error| {
            ProviderError::invalid_request(format!("failed to encode request body: {error}"))
        })?;
        let base = config.base_url_or_default()?;
        Ok(PreparedRequest {
            url: responses_endpoint(&base),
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
        parse_response_value(&value)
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
        let mut state = ResponsesStreamState::default();
        read_sse_events(reader.as_mut(), cancel, PROVIDER, |event| {
            let value = match parse_sse_json(&event, PROVIDER)? {
                Some(value) => value,
                None => return Ok(()),
            };
            let event_type = value.get("type").and_then(Value::as_str).unwrap_or("");
            match event_type {
                "response.created" | "response.in_progress" => {
                    if let Some(response) = value.get("response") {
                        if state.id.is_none() {
                            state.id = response
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                        }
                        if state.model.is_none() {
                            state.model = response
                                .get("model")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                        }
                    }
                }
                "response.output_item.added" => {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    if let Some(item) = value.get("item") {
                        match item.get("type").and_then(Value::as_str).unwrap_or("") {
                            "message" => {
                                let initial = item_text(item);
                                let slot = state.slots.entry(index).or_insert_with(|| {
                                    ResponseSlot::Text {
                                        text: String::new(),
                                    }
                                });
                                if !initial.is_empty() {
                                    if let ResponseSlot::Text { text } = slot {
                                        text.push_str(&initial);
                                    }
                                    sink(StreamEvent::TextDelta {
                                        index,
                                        text: initial,
                                    })?;
                                }
                            }
                            "reasoning" => {
                                let initial = item_reasoning_text(item);
                                let slot = state.slots.entry(index).or_insert_with(|| {
                                    ResponseSlot::Reasoning {
                                        text: String::new(),
                                        signature: None,
                                    }
                                });
                                if !initial.is_empty() {
                                    if let ResponseSlot::Reasoning { text, .. } = slot {
                                        text.push_str(&initial);
                                    }
                                    sink(StreamEvent::ReasoningDelta {
                                        index,
                                        text: initial,
                                    })?;
                                }
                            }
                            "function_call" => {
                                let id = item
                                    .get("call_id")
                                    .and_then(Value::as_str)
                                    .or_else(|| item.get("id").and_then(Value::as_str))
                                    .filter(|value| !value.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("call_{index}"));
                                let name = item
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let arguments = item
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                state.slots.insert(
                                    index,
                                    ResponseSlot::ToolCall {
                                        id: id.clone(),
                                        name: name.clone(),
                                        arguments_json: arguments.clone(),
                                    },
                                );
                                sink(StreamEvent::ToolCallDelta {
                                    index,
                                    id: Some(id),
                                    name: Some(name),
                                    arguments_delta: arguments,
                                })?;
                            }
                            _ => {}
                        }
                    }
                }
                "response.output_text.delta" | "response.refusal.delta" => {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let delta = value
                        .get("delta")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !delta.is_empty() {
                        let slot = state
                            .slots
                            .entry(index)
                            .or_insert_with(|| ResponseSlot::Text {
                                text: String::new(),
                            });
                        if let ResponseSlot::Text { text } = slot {
                            text.push_str(&delta);
                        }
                        sink(StreamEvent::TextDelta { index, text: delta })?;
                    }
                }
                "response.output_text.done" | "response.refusal.done" => {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let final_text = value
                        .get("text")
                        .or_else(|| value.get("refusal"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !final_text.is_empty() {
                        let slot = state
                            .slots
                            .entry(index)
                            .or_insert_with(|| ResponseSlot::Text {
                                text: String::new(),
                            });
                        if let ResponseSlot::Text { text } = slot {
                            if let Some(remainder) = text_remainder(text, &final_text) {
                                sink(StreamEvent::TextDelta {
                                    index,
                                    text: remainder,
                                })?;
                            }
                            *text = final_text;
                        }
                    }
                }
                "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let delta = value
                        .get("delta")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !delta.is_empty() {
                        let slot =
                            state
                                .slots
                                .entry(index)
                                .or_insert_with(|| ResponseSlot::Reasoning {
                                    text: String::new(),
                                    signature: None,
                                });
                        if let ResponseSlot::Reasoning { text, .. } = slot {
                            text.push_str(&delta);
                        }
                        sink(StreamEvent::ReasoningDelta { index, text: delta })?;
                    }
                }
                "response.reasoning_summary_text.done" | "response.reasoning_text.done" => {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let final_text = value
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !final_text.is_empty() {
                        let slot =
                            state
                                .slots
                                .entry(index)
                                .or_insert_with(|| ResponseSlot::Reasoning {
                                    text: String::new(),
                                    signature: None,
                                });
                        if let ResponseSlot::Reasoning { text, .. } = slot {
                            if let Some(remainder) = text_remainder(text, &final_text) {
                                sink(StreamEvent::ReasoningDelta {
                                    index,
                                    text: remainder,
                                })?;
                            }
                            *text = final_text;
                        }
                    }
                }
                "response.reasoning_summary_part.done" => {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    if let Some(ResponseSlot::Reasoning { text, .. }) = state.slots.get_mut(&index)
                    {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                            sink(StreamEvent::ReasoningDelta {
                                index,
                                text: "\n\n".into(),
                            })?;
                        }
                    }
                }
                "response.function_call_arguments.delta" => {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let delta = value
                        .get("delta")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !delta.is_empty() {
                        let slot =
                            state
                                .slots
                                .entry(index)
                                .or_insert_with(|| ResponseSlot::ToolCall {
                                    id: format!("call_{index}"),
                                    name: String::new(),
                                    arguments_json: String::new(),
                                });
                        if let ResponseSlot::ToolCall { arguments_json, .. } = slot {
                            arguments_json.push_str(&delta);
                        }
                        sink(StreamEvent::ToolCallDelta {
                            index,
                            id: None,
                            name: None,
                            arguments_delta: delta,
                        })?;
                    }
                }
                "response.function_call_arguments.done" => {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let final_arguments = value
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !final_arguments.is_empty() {
                        let slot =
                            state
                                .slots
                                .entry(index)
                                .or_insert_with(|| ResponseSlot::ToolCall {
                                    id: format!("call_{index}"),
                                    name: String::new(),
                                    arguments_json: String::new(),
                                });
                        if let ResponseSlot::ToolCall { arguments_json, .. } = slot {
                            if let Some(remainder) =
                                text_remainder(arguments_json, &final_arguments)
                            {
                                sink(StreamEvent::ToolCallDelta {
                                    index,
                                    id: None,
                                    name: None,
                                    arguments_delta: remainder,
                                })?;
                            }
                            *arguments_json = final_arguments;
                        }
                    }
                }
                "response.output_item.done" => {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    if let Some(item) = value.get("item") {
                        match item.get("type").and_then(Value::as_str).unwrap_or("") {
                            "message" => {
                                let final_text = item_text(item);
                                let slot = state.slots.entry(index).or_insert_with(|| {
                                    ResponseSlot::Text {
                                        text: String::new(),
                                    }
                                });
                                if let ResponseSlot::Text { text } = slot {
                                    if let Some(remainder) = text_remainder(text, &final_text) {
                                        sink(StreamEvent::TextDelta {
                                            index,
                                            text: remainder,
                                        })?;
                                    }
                                    *text = final_text;
                                }
                            }
                            "reasoning" => {
                                let final_text = item_reasoning_text(item);
                                let signature = serde_json::to_string(item).ok();
                                let slot = state.slots.entry(index).or_insert_with(|| {
                                    ResponseSlot::Reasoning {
                                        text: String::new(),
                                        signature: None,
                                    }
                                });
                                if let ResponseSlot::Reasoning {
                                    text,
                                    signature: current_signature,
                                } = slot
                                {
                                    if let Some(remainder) = text_remainder(text, &final_text) {
                                        sink(StreamEvent::ReasoningDelta {
                                            index,
                                            text: remainder,
                                        })?;
                                    }
                                    *text = final_text;
                                    *current_signature = signature;
                                }
                            }
                            "function_call" => {
                                let final_arguments = item
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let id = item
                                    .get("call_id")
                                    .and_then(Value::as_str)
                                    .or_else(|| item.get("id").and_then(Value::as_str))
                                    .filter(|value| !value.is_empty())
                                    .map(str::to_string);
                                let name = item
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .filter(|value| !value.is_empty())
                                    .map(str::to_string);
                                let slot = state.slots.entry(index).or_insert_with(|| {
                                    ResponseSlot::ToolCall {
                                        id: id.clone().unwrap_or_else(|| format!("call_{index}")),
                                        name: name.clone().unwrap_or_default(),
                                        arguments_json: String::new(),
                                    }
                                });
                                if let ResponseSlot::ToolCall {
                                    id: slot_id,
                                    name: slot_name,
                                    arguments_json,
                                } = slot
                                {
                                    if let Some(id) = id {
                                        *slot_id = id;
                                    }
                                    if let Some(name) = name {
                                        *slot_name = name;
                                    }
                                    if let Some(remainder) =
                                        text_remainder(arguments_json, &final_arguments)
                                    {
                                        sink(StreamEvent::ToolCallDelta {
                                            index,
                                            id: None,
                                            name: None,
                                            arguments_delta: remainder,
                                        })?;
                                    }
                                    *arguments_json = final_arguments;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "response.completed" | "response.incomplete" => {
                    if let Some(response) = value.get("response") {
                        let parsed = parse_response_value(response)?;
                        state.id = parsed.id.clone();
                        state.model = parsed.model.clone();
                        state.usage = parsed.usage.clone();
                        state.saw_usage = true;
                        state.final_response = Some(parsed);
                        state.completed = true;
                    }
                }
                "response.failed" => {
                    let response = value.get("response").cloned().unwrap_or(Value::Null);
                    return Err(failed_response_error(&response));
                }
                "error" => {
                    let message = value
                        .get("message")
                        .and_then(Value::as_str)
                        .or_else(|| value.pointer("/error/message").and_then(Value::as_str))
                        .unwrap_or("OpenAI Responses stream error")
                        .to_string();
                    let mut detail = message.clone();
                    for key in ["code", "type"] {
                        if let Some(field) = value.get(key).and_then(Value::as_str) {
                            detail.push(' ');
                            detail.push_str(field);
                        }
                    }
                    let code = classify_text(&detail);
                    return Err(ProviderError::new(code, message).with_provider(PROVIDER));
                }
                _ => {}
            }
            Ok(())
        })?;
        if cancel.is_cancelled() {
            return Err(ProviderError::cancelled().with_provider(PROVIDER));
        }
        if !state.completed {
            return Err(ProviderError::stream_closed(
                PROVIDER,
                "stream ended without response.completed",
            ));
        }
        let response = match state.final_response {
            Some(response) => response,
            None => build_response_from_slots(&state),
        };
        if response.blocks.is_empty() && response.finish_reason == FinishReason::Stop {
            return Err(ProviderError::empty_response(PROVIDER));
        }
        if state.saw_usage || !response.usage.is_zero() {
            sink(StreamEvent::Usage {
                usage: response.usage.clone(),
            })?;
        }
        sink(StreamEvent::Finish {
            finish_reason: response.finish_reason.clone(),
            usage: response.usage.clone(),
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

fn responses_endpoint(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/responses") {
        base.to_string()
    } else {
        format!("{base}/responses")
    }
}

fn parse_response_value(value: &Value) -> Result<ChatResponse, ProviderError> {
    if value.get("output").is_none() && value.get("error").is_some() {
        return Err(error_from_value(PROVIDER, value));
    }
    let id = value.get("id").and_then(Value::as_str).map(str::to_string);
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let status = value.get("status").and_then(Value::as_str);
    if status == Some("failed") {
        return Err(failed_response_error(value));
    }
    if status == Some("cancelled") {
        return Err(ProviderError::cancelled().with_provider(PROVIDER));
    }
    let mut blocks = Vec::new();
    if let Some(output) = value.get("output").and_then(Value::as_array) {
        for (index, item) in output.iter().enumerate() {
            match item.get("type").and_then(Value::as_str).unwrap_or("") {
                "message" => {
                    let text = item_text(item);
                    if !text.is_empty() {
                        blocks.push(ContentBlock::Text { text });
                    }
                }
                "reasoning" => {
                    let text = item_reasoning_text(item);
                    let signature = serde_json::to_string(item).ok();
                    if !text.is_empty() || signature.is_some() {
                        blocks.push(ContentBlock::Reasoning { text, signature });
                    }
                }
                "function_call" => {
                    let id = item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("id").and_then(Value::as_str))
                        .filter(|value| !value.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{index}"));
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| {
                            ProviderError::malformed_response(
                                PROVIDER,
                                "function_call item is missing name",
                            )
                        })?
                        .to_string();
                    let raw_arguments = item
                        .get("arguments")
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
                _ => {}
            }
        }
    }
    if blocks.is_empty() {
        if let Some(text) = value.get("output_text").and_then(Value::as_str) {
            if !text.is_empty() {
                blocks.push(ContentBlock::Text {
                    text: text.to_string(),
                });
            }
        }
    }
    let has_tool_calls = blocks
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolCall { .. }));
    let incomplete_reason = value
        .pointer("/incomplete_details/reason")
        .and_then(Value::as_str);
    let finish_reason = map_finish_reason(status, incomplete_reason, has_tool_calls);
    let raw_finish_reason = match (status, incomplete_reason) {
        (Some(status), Some(reason)) => Some(format!("{status}.{reason}")),
        (Some(status), None) => Some(status.to_string()),
        _ => None,
    };
    let usage = value.get("usage").map(map_usage).unwrap_or_default();
    let response =
        ChatResponse::from_blocks(id, model, blocks, finish_reason, raw_finish_reason, usage);
    if response.blocks.is_empty() && response.finish_reason == FinishReason::Stop {
        return Err(ProviderError::empty_response(PROVIDER));
    }
    Ok(response)
}

fn item_text(item: &Value) -> String {
    let Some(content) = item.get("content") else {
        return String::new();
    };
    if let Some(text) = content.as_str() {
        return text.to_string();
    }
    let Some(parts) = content.as_array() else {
        return String::new();
    };
    let mut text = String::new();
    for part in parts {
        if let Some(part_text) = part
            .get("text")
            .and_then(Value::as_str)
            .or_else(|| part.get("refusal").and_then(Value::as_str))
            .or_else(|| part.as_str())
        {
            text.push_str(part_text);
        }
    }
    text
}

fn item_reasoning_text(item: &Value) -> String {
    let mut summary = Vec::new();
    if let Some(parts) = item.get("summary").and_then(Value::as_array) {
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    summary.push(text.to_string());
                }
            }
        }
    }
    if !summary.is_empty() {
        return summary.join("\n\n");
    }
    let mut content = Vec::new();
    if let Some(parts) = item.get("content").and_then(Value::as_array) {
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    content.push(text.to_string());
                }
            }
        }
    }
    content.join("\n\n")
}

fn failed_response_error(response: &Value) -> ProviderError {
    let error = response.get("error");
    let message = error
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .or_else(|| response.get("message").and_then(Value::as_str))
        .unwrap_or("OpenAI Responses request failed")
        .to_string();
    let mut detail = message.clone();
    for key in ["code", "type", "param"] {
        if let Some(field) = error
            .and_then(|error| error.get(key))
            .and_then(Value::as_str)
        {
            detail.push(' ');
            detail.push_str(field);
        }
    }
    if let Some(reason) = response
        .pointer("/incomplete_details/reason")
        .and_then(Value::as_str)
    {
        detail.push(' ');
        detail.push_str(reason);
    }
    let code = classify_text(&detail);
    let code = if code == ProviderErrorCode::Unknown {
        ProviderErrorCode::Server
    } else {
        code
    };
    ProviderError::new(code, truncate_text(&message, 600)).with_provider(PROVIDER)
}

fn map_finish_reason(
    status: Option<&str>,
    incomplete_reason: Option<&str>,
    has_tool_calls: bool,
) -> FinishReason {
    match status {
        Some("completed") | None | Some("in_progress") | Some("queued") => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some("incomplete") => match incomplete_reason {
            Some("max_output_tokens") => FinishReason::MaxTokens,
            Some("content_filter") => FinishReason::ContentFilter,
            _ => FinishReason::Unknown,
        },
        Some(_) => FinishReason::Unknown,
    }
}

fn map_usage(value: &Value) -> TokenUsage {
    let input_total = value
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = value
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = value.get("total_tokens").and_then(Value::as_u64);
    let cached = value
        .pointer("/input_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = value
        .pointer("/input_tokens_details/cache_write_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning = value
        .pointer("/output_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let input = input_total
        .saturating_sub(cached)
        .saturating_sub(cache_write);
    let derived = input + output + cached + cache_write;
    TokenUsage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: total.or(
            if input_total > 0 || output > 0 || cached > 0 || cache_write > 0 {
                Some(derived)
            } else {
                None
            },
        ),
        cache_read_tokens: cached,
        cache_write_tokens: cache_write,
        reasoning_tokens: reasoning,
    }
}

fn text_remainder(previous: &str, final_text: &str) -> Option<String> {
    if final_text.len() > previous.len() && final_text.starts_with(previous) {
        Some(final_text[previous.len()..].to_string())
    } else if previous.is_empty() && !final_text.is_empty() {
        Some(final_text.to_string())
    } else {
        None
    }
}

#[derive(Default)]
struct ResponsesStreamState {
    id: Option<String>,
    model: Option<String>,
    slots: BTreeMap<usize, ResponseSlot>,
    final_response: Option<ChatResponse>,
    usage: TokenUsage,
    saw_usage: bool,
    completed: bool,
}

enum ResponseSlot {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
        signature: Option<String>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments_json: String,
    },
}

fn build_response_from_slots(state: &ResponsesStreamState) -> ChatResponse {
    let mut blocks = Vec::new();
    for slot in state.slots.values() {
        match slot {
            ResponseSlot::Text { text } => {
                if !text.is_empty() {
                    blocks.push(ContentBlock::Text { text: text.clone() });
                }
            }
            ResponseSlot::Reasoning { text, signature } => {
                if !text.is_empty() || signature.is_some() {
                    blocks.push(ContentBlock::Reasoning {
                        text: text.clone(),
                        signature: signature.clone(),
                    });
                }
            }
            ResponseSlot::ToolCall {
                id,
                name,
                arguments_json,
            } => {
                if !name.is_empty() {
                    match parse_tool_arguments(name, arguments_json) {
                        Ok((arguments, arguments_json)) => {
                            blocks.push(ContentBlock::ToolCall {
                                id: id.clone(),
                                name: name.clone(),
                                arguments,
                                arguments_json,
                            });
                        }
                        Err(_) => {
                            blocks.push(ContentBlock::ToolCall {
                                id: id.clone(),
                                name: name.clone(),
                                arguments: json!({}),
                                arguments_json: arguments_json.clone(),
                            });
                        }
                    }
                }
            }
        }
    }
    let has_tool_calls = blocks
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolCall { .. }));
    ChatResponse::from_blocks(
        state.id.clone(),
        state.model.clone(),
        blocks,
        if has_tool_calls {
            FinishReason::ToolCalls
        } else {
            FinishReason::Stop
        },
        None,
        state.usage.clone(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CompatConfig, ProviderKind};
    use crate::types::{ChatMessage, ReasoningOptions, ToolCall, ToolDefinition};

    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::OpenAiResponses,
            base_url: Some("http://127.0.0.1:9/v1".into()),
            api_key: Some(SecretString::new("sk-test")),
            model: Some("gpt-test".into()),
            compat: CompatConfig {
                openai_responses_send_stop: Some(true),
                ..CompatConfig::default()
            },
            ..ProviderConfig::default()
        }
    }

    #[test]
    fn request_mapping_covers_input_tools_reasoning_and_json_schema() {
        let adapter = OpenAiResponsesAdapter;
        let cfg = config();
        let request = ChatRequest {
            messages: vec![
                ChatMessage::system("system prompt"),
                ChatMessage::user("hello"),
                ChatMessage {
                    role: Role::Assistant,
                    content: Some("calling".into()),
                    reasoning: Some("thinking".into()),
                    reasoning_signature: Some(
                        "{\"type\":\"reasoning\",\"id\":\"rs_1\",\"summary\":[]}".into(),
                    ),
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
                description: "Click".into(),
                parameters: json!({"type": "object"}),
                strict: Some(true),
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
            extra_body: Some(json!({"nested": {"b": 2}})),
            ..ChatRequest::default()
        };
        let cfg = ProviderConfig {
            headers: BTreeMap::from([("x-config".into(), "cfg".into())]),
            extra_body: Some(json!({"nested": {"a": 1}})),
            ..cfg
        };
        let prepared = adapter
            .build_request(&cfg, &request, false, cfg.api_key.as_ref())
            .unwrap();
        assert_eq!(prepared.url, "http://127.0.0.1:9/v1/responses");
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
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], false);
        assert_eq!(body["max_output_tokens"], 256);
        assert_eq!(body["temperature"], 0.2);
        assert_eq!(body["top_p"], 0.9);
        assert_eq!(body["stop"][0], "END");
        assert_eq!(body["input"][0]["role"], "system");
        assert_eq!(body["input"][1]["content"][0]["type"], "input_text");
        assert_eq!(body["input"][2]["type"], "reasoning");
        assert_eq!(body["input"][3]["type"], "message");
        assert_eq!(body["input"][3]["content"][0]["type"], "output_text");
        assert_eq!(body["input"][4]["type"], "function_call");
        assert_eq!(body["input"][4]["call_id"], "call_1");
        assert_eq!(body["input"][5]["type"], "function_call_output");
        assert_eq!(body["input"][5]["call_id"], "call_1");
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["name"], "click");
        assert_eq!(body["tools"][0]["strict"], true);
        assert_eq!(body["tool_choice"]["type"], "function");
        assert_eq!(body["tool_choice"]["name"], "click");
        assert_eq!(body["text"]["format"]["type"], "json_schema");
        assert_eq!(body["text"]["format"]["name"], "plan");
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["reasoning"]["summary"], "auto");
        assert_eq!(body["include"][0], "reasoning.encrypted_content");
        assert_eq!(body["nested"]["a"], 1);
        assert_eq!(body["nested"]["b"], 2);
    }

    #[test]
    fn response_mapping_extracts_output_items_and_usage() {
        let adapter = OpenAiResponsesAdapter;
        let body = json!({
            "id": "resp_1",
            "model": "gpt-test",
            "status": "completed",
            "output": [
                {"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "hmm"}]},
                {"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": "hello", "annotations": []}]},
                {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "click", "arguments": "{\"target\":\"banana.button\"}"}
            ],
            "usage": {
                "input_tokens": 100,
                "output_tokens": 20,
                "total_tokens": 120,
                "input_tokens_details": {"cached_tokens": 30},
                "output_tokens_details": {"reasoning_tokens": 5}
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
        assert_eq!(response.usage.input_tokens, 70);
        assert_eq!(response.usage.cache_read_tokens, 30);
        assert_eq!(response.usage.reasoning_tokens, 5);
        assert_eq!(response.usage.total_tokens, Some(120));
    }

    #[test]
    fn default_request_omits_stop_and_maps_json_object() {
        let adapter = OpenAiResponsesAdapter;
        let mut cfg = config();
        cfg.compat.openai_responses_send_stop = None;
        let request = ChatRequest {
            messages: vec![ChatMessage::user("hello")],
            stop: vec!["END".into()],
            response_format: Some(ResponseFormat::JsonObject),
            ..ChatRequest::default()
        };
        let prepared = adapter
            .build_request(&cfg, &request, false, cfg.api_key.as_ref())
            .unwrap();
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert!(body.get("stop").is_none());
        assert_eq!(body["text"]["format"]["type"], "json_object");
    }

    #[test]
    fn reasoning_budget_without_effort_is_rejected() {
        let adapter = OpenAiResponsesAdapter;
        let cfg = config();
        let request = ChatRequest {
            messages: vec![ChatMessage::user("hello")],
            reasoning: Some(ReasoningOptions {
                budget_tokens: Some(1024),
                ..ReasoningOptions::default()
            }),
            ..ChatRequest::default()
        };
        let error = adapter
            .build_request(&cfg, &request, false, cfg.api_key.as_ref())
            .unwrap_err();
        assert_eq!(error.code, ProviderErrorCode::UnsupportedOption);
    }

    #[test]
    fn failed_response_maps_context_overflow_error() {
        let adapter = OpenAiResponsesAdapter;
        let body = json!({
            "id": "resp_failed",
            "status": "failed",
            "error": {
                "message": "This model's maximum context length is 8192 tokens",
                "code": "context_length_exceeded"
            }
        });
        let error = adapter
            .parse_response(HttpRawResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: serde_json::to_vec(&body).unwrap(),
            })
            .unwrap_err();
        assert_eq!(error.code, ProviderErrorCode::ContextWindowExceeded);
    }
}

#[cfg(test)]
mod image_payload_tests {
    use super::*;
    use crate::config::{ProviderConfig, ProviderKind, SecretString};
    use crate::types::{ChatMessage, ImagePart};
    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::OpenAiResponses,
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
    fn sends_input_image_uri_and_rejects_non_vision_configuration() {
        let adapter = OpenAiResponsesAdapter;
        let cfg = config();
        let prepared = adapter
            .build_request(&cfg, &image_request(), false, cfg.api_key.as_ref())
            .unwrap();
        let body: Value = serde_json::from_slice(&prepared.body).unwrap();
        let content = &body["input"][0]["content"];
        assert_eq!(content[0]["type"], "input_text");
        assert_eq!(content[1]["type"], "input_image");
        assert_eq!(content[1]["image_url"], "data:image/png;base64,AQIDBA==");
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
