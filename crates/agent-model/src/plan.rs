use std::sync::Arc;

use agent_contracts::{
    ActionKind, AgentAction, ContextRole, ModelRequest, ModelResponse, Plan, Rect,
};
use serde_json::{json, Map, Value};

use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{truncate_text, ProviderError, ProviderErrorCode};
use crate::provider::ChatProvider;
use crate::types::{
    CancelToken, ChatMessage, ChatRequest, ChatResponse, ResponseFormat, StreamEvent, ToolCall,
    ToolDefinition,
};
use crate::LlmProvider;

pub const PLAN_SYSTEM_PROMPT: &str = "You are Banana's planning model. Convert the user goal and UI context into a typed action plan. Respond with a single JSON object matching the banana_plan schema. Allowed action kinds are list, click, type, scroll, drag, screenshot. Do not emit code, shell commands, or prose outside the JSON object.";

/// JSON Schema used for structured plan output across all three providers.
pub fn plan_response_schema() -> Value {
    let rect_schema = json!({
        "type": "object",
        "properties": {
            "x": {"type": "number"},
            "y": {"type": "number"},
            "width": {"type": "number"},
            "height": {"type": "number"}
        },
        "required": ["x", "y", "width", "height"],
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "properties": {
            "plan": {
                "type": "object",
                "properties": {
                    "actions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": {
                                    "type": "string",
                                    "enum": ["list", "click", "type", "scroll", "drag", "screenshot"]
                                },
                                "target": {"type": "string"},
                                "text": {"type": "string"},
                                "delta": rect_schema,
                                "to": rect_schema
                            },
                            "required": ["kind"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["actions"],
                "additionalProperties": false
            },
            "rationale": {"type": "string"}
        },
        "required": ["plan"],
        "additionalProperties": false
    })
}

/// Adapts a generic [`ChatProvider`] to the typed plan contract consumed by `/agent/runtime`.
pub struct ProviderLlmAdapter {
    provider: Arc<dyn ChatProvider>,
    config: ProviderConfig,
}

impl ProviderLlmAdapter {
    pub fn new(provider: Arc<dyn ChatProvider>, config: ProviderConfig) -> Self {
        Self { provider, config }
    }

    pub fn provider_kind(&self) -> ProviderKind {
        self.provider.kind()
    }

    pub fn build_chat_request(&self, request: &ModelRequest) -> Result<ChatRequest, ProviderError> {
        let mut messages = Vec::new();
        messages.push(ChatMessage::system(PLAN_SYSTEM_PROMPT));
        for entry in &request.history {
            match entry.role {
                ContextRole::System => messages.push(ChatMessage::system(entry.content.clone())),
                ContextRole::User => messages.push(ChatMessage::user(entry.content.clone())),
                ContextRole::Assistant => {
                    messages.push(ChatMessage::assistant(entry.content.clone()))
                }
                ContextRole::Tool => {
                    messages.push(ChatMessage::user(format!("Tool result: {}", entry.content)))
                }
            }
        }
        let elements = serde_json::to_string(&request.elements).unwrap_or_else(|_| "[]".into());
        let tools = serde_json::to_string(&request.tools).unwrap_or_else(|_| "[]".into());
        let scope = match &request.session_id {
            Some(session_id) => format!(
                "\n\nSession: {}\nPreset: {}",
                session_id,
                request.preset.as_str()
            ),
            None => String::new(),
        };
        messages.push(ChatMessage::user(format!(
            "Goal: {}\n\nUI elements (JSON):\n{}\n\nAvailable tools (JSON):\n{}{}\n\nReturn only the JSON object matching the banana_plan schema.",
            request.goal, elements, tools, scope
        )));
        let tool_definitions = request
            .tools
            .iter()
            .map(|tool| ToolDefinition {
                name: tool.name.clone(),
                description: tool.description.clone(),
                parameters: tool.input_schema.clone(),
                strict: None,
            })
            .collect();
        Ok(ChatRequest {
            provider: None,
            model: self.config.model.clone(),
            messages,
            tools: tool_definitions,
            tool_choice: None,
            response_format: Some(ResponseFormat::JsonSchema {
                name: "banana_plan".into(),
                schema: plan_response_schema(),
                strict: None,
                description: Some("Typed Banana plan response".into()),
            }),
            session_id: request.session_id.clone(),
            preset: Some(request.preset),
            ..ChatRequest::default()
        })
    }

    pub fn parse_chat_response(response: &ChatResponse) -> Result<ModelResponse, ProviderError> {
        if !response.tool_calls.is_empty() {
            let mut actions = Vec::new();
            for call in &response.tool_calls {
                actions.push(action_from_tool_call(call)?);
            }
            let rationale = response.content.trim();
            return Ok(ModelResponse {
                plan: Plan { actions },
                rationale: if rationale.is_empty() {
                    None
                } else {
                    Some(rationale.to_string())
                },
            });
        }
        let text = response.content.trim();
        if text.is_empty() {
            return Err(ProviderError::new(
                ProviderErrorCode::EmptyResponse,
                "model response has no JSON content or tool calls",
            ));
        }
        let value = parse_json_value(text)?;
        if let Ok(response) = serde_json::from_value::<ModelResponse>(value.clone()) {
            return Ok(response);
        }
        match serde_json::from_value::<Plan>(value) {
            Ok(plan) => Ok(ModelResponse {
                plan,
                rationale: None,
            }),
            Err(error) => Err(ProviderError::new(
                ProviderErrorCode::MalformedResponse,
                format!(
                    "model response is not a valid plan: {error}; received {}",
                    truncate_text(text, 300)
                ),
            )),
        }
    }
}

impl LlmProvider for ProviderLlmAdapter {
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let chat = self.build_chat_request(request)?;
        let cancel = CancelToken::new();
        let response = self.provider.complete(&chat, &cancel)?;
        Self::parse_chat_response(&response)
    }

    fn stream(&self, request: &ModelRequest) -> Result<Vec<String>, ProviderError> {
        let chat = self.build_chat_request(request)?;
        let cancel = CancelToken::new();
        let mut chunks = Vec::new();
        let response = self.provider.stream(&chat, &cancel, &mut |event| {
            if let StreamEvent::TextDelta { text, .. } = event {
                chunks.push(text);
            }
            Ok(())
        })?;
        if chunks.is_empty() {
            let parsed = Self::parse_chat_response(&response)?;
            let text = serde_json::to_string(&parsed).map_err(|error| {
                ProviderError::new(ProviderErrorCode::MalformedResponse, error.to_string())
            })?;
            return Ok(text
                .as_bytes()
                .chunks(32)
                .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
                .collect());
        }
        Ok(chunks)
    }
}

fn parse_json_value(text: &str) -> Result<Value, ProviderError> {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Ok(value);
    }
    let trimmed = text
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Ok(value);
    }
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if start < end {
            if let Ok(value) = serde_json::from_str::<Value>(&trimmed[start..=end]) {
                return Ok(value);
            }
        }
    }
    Err(ProviderError::new(
        ProviderErrorCode::MalformedResponse,
        format!(
            "model response is not valid JSON: {}",
            truncate_text(text, 300)
        ),
    ))
}

fn action_from_tool_call(call: &ToolCall) -> Result<AgentAction, ProviderError> {
    let kind = match call.name.to_ascii_lowercase().as_str() {
        "list" => ActionKind::List,
        "click" => ActionKind::Click,
        "type" => ActionKind::Type,
        "scroll" => ActionKind::Scroll,
        "drag" => ActionKind::Drag,
        "screenshot" => ActionKind::Screenshot,
        other => {
            return Err(ProviderError::invalid_tool_arguments(
                &call.name,
                format!("unknown action tool \"{other}\""),
            ))
        }
    };
    let arguments = match &call.arguments {
        Value::Object(object) => object.clone(),
        Value::Null => Map::new(),
        _ => {
            return Err(ProviderError::invalid_tool_arguments(
                &call.name,
                "expected a JSON object",
            ))
        }
    };
    let target = optional_string_arg(&arguments, "target", &call.name)?;
    let text = optional_string_arg(&arguments, "text", &call.name)?;
    let delta = optional_rect_arg(&arguments, "delta", &call.name)?;
    let to = optional_rect_arg(&arguments, "to", &call.name)?;
    Ok(AgentAction {
        kind,
        target,
        text,
        delta,
        to,
    })
}

fn optional_string_arg(
    arguments: &Map<String, Value>,
    key: &str,
    tool: &str,
) -> Result<Option<String>, ProviderError> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(other) => Err(ProviderError::invalid_tool_arguments(
            tool,
            format!("{key} must be a string, received {other}"),
        )),
    }
}

fn optional_rect_arg(
    arguments: &Map<String, Value>,
    key: &str,
    tool: &str,
) -> Result<Option<Rect>, ProviderError> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value::<Rect>(value.clone())
            .map(Some)
            .map_err(|error| {
                ProviderError::invalid_tool_arguments(tool, format!("{key} is invalid: {error}"))
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SecretString;
    use crate::mock::MockProvider;
    use crate::types::{ContentBlock, FinishReason};

    #[test]
    fn schema_describes_typed_plan() {
        let schema = plan_response_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(
            schema["properties"]["plan"]["properties"]["actions"]["items"]["properties"]["kind"]
                ["enum"][0],
            "list"
        );
        assert_eq!(
            schema["properties"]["plan"]["properties"]["actions"]["items"]["required"][0],
            "kind"
        );
    }

    #[test]
    fn request_builder_attaches_schema_tools_and_context() {
        let config = ProviderConfig {
            kind: ProviderKind::Mock,
            model: Some("test-model".into()),
            api_key: Some(SecretString::new("unused")),
            ..ProviderConfig::default()
        };
        let adapter = ProviderLlmAdapter::new(Arc::new(MockProvider), config);
        let request = ModelRequest {
            goal: "click banana.button".into(),
            history: vec![agent_contracts::ContextEntry {
                session_id: "demo".into(),
                sequence: 1,
                role: ContextRole::User,
                content: "earlier".into(),
                preset: None,
                name: None,
                tool_call_id: None,
                tool_calls: None,
                is_error: None,

                images: None,
                reasoning: None,
                duration_ms: None,
            }],
            elements: vec![agent_contracts::UiElement {
                id: "banana.button".into(),
                label: "Banana".into(),
                kind: "button".into(),
                disabled: false,
                bounds: Some(Rect::new(0.0, 0.0, 10.0, 10.0)),
            }],
            tools: vec![agent_contracts::ToolSchema {
                name: "click".into(),
                description: "Click an element".into(),
                input_schema: json!({"type": "object"}),
                risk: agent_contracts::ToolRisk::Navigate,
            }],
            session_id: Some("demo".into()),
            preset: agent_contracts::AgentPreset::Banana,
        };
        let chat = adapter.build_chat_request(&request).unwrap();
        assert_eq!(chat.model.as_deref(), Some("test-model"));
        assert_eq!(chat.session_id.as_deref(), Some("demo"));
        assert_eq!(chat.preset, Some(agent_contracts::AgentPreset::Banana));
        assert_eq!(chat.tools.len(), 1);
        assert_eq!(chat.tools[0].name, "click");
        match chat.response_format.as_ref().unwrap() {
            ResponseFormat::JsonSchema { name, .. } => assert_eq!(name, "banana_plan"),
            other => panic!("unexpected response format: {other:?}"),
        }
        assert!(chat.messages.iter().any(|message| message
            .content
            .as_deref()
            .map(|content| content.contains("click banana.button"))
            .unwrap_or(false)));
        assert!(chat.messages.iter().any(|message| message
            .content
            .as_deref()
            .map(|content| content.contains("banana.button"))
            .unwrap_or(false)));
        let final_prompt = chat
            .messages
            .last()
            .and_then(|message| message.content.as_deref())
            .unwrap();
        assert!(final_prompt.contains("Session: demo"));
        assert!(final_prompt.contains("Preset: banana"));
        assert!(final_prompt.contains("banana_plan schema"));
    }

    #[test]
    fn parses_json_text_and_tool_calls() {
        let json_response = ChatResponse::from_blocks(
            Some("1".into()),
            Some("m".into()),
            vec![ContentBlock::Text {
                text: "```json\n{\"plan\":{\"actions\":[{\"kind\":\"click\",\"target\":\"banana.button\"}]},\"rationale\":\"ok\"}\n```".into(),
            }],
            FinishReason::Stop,
            Some("stop".into()),
            Default::default(),
        );
        let parsed = ProviderLlmAdapter::parse_chat_response(&json_response).unwrap();
        assert_eq!(
            parsed.plan.actions,
            vec![AgentAction::click("banana.button")]
        );
        assert_eq!(parsed.rationale.as_deref(), Some("ok"));

        let tool_response = ChatResponse::from_blocks(
            Some("2".into()),
            Some("m".into()),
            vec![ContentBlock::ToolCall {
                id: "call_1".into(),
                name: "click".into(),
                arguments: json!({"target": "banana.button"}),
                arguments_json: "{\"target\":\"banana.button\"}".into(),
            }],
            FinishReason::ToolCalls,
            Some("tool_calls".into()),
            Default::default(),
        );
        let parsed = ProviderLlmAdapter::parse_chat_response(&tool_response).unwrap();
        assert_eq!(
            parsed.plan.actions,
            vec![AgentAction::click("banana.button")]
        );
    }
}
