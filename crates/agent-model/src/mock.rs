use agent_contracts::{AgentAction, ModelRequest, ModelResponse, Plan};
use serde_json::{json, Value};

use crate::config::ProviderKind;
use crate::error::ProviderError;
use crate::provider::ChatProvider;
use crate::types::{
    CancelToken, ChatRequest, ChatResponse, ContentBlock, FinishReason, Role, StreamEvent,
    TokenUsage, ToolCall,
};
use crate::LlmProvider;

#[derive(Clone, Debug, Default)]
pub struct MockProvider;

impl MockProvider {
    fn heuristic(goal: &str) -> Plan {
        let goal = goal.to_ascii_lowercase();
        if goal.contains("type") {
            Plan {
                actions: vec![AgentAction::type_text("banana.input", "hello from Banana")],
            }
        } else if goal.contains("click") || goal.contains("fly") {
            Plan {
                actions: vec![AgentAction::click("banana.button")],
            }
        } else if goal.contains("scroll") {
            Plan {
                actions: vec![agent_contracts::AgentAction {
                    kind: agent_contracts::ActionKind::Scroll,
                    target: Some("banana.viewport".into()),
                    text: None,
                    delta: Some(agent_contracts::Rect::new(0.0, -120.0, 0.0, 0.0)),
                    to: None,
                }],
            }
        } else {
            Plan {
                actions: vec![AgentAction::list()],
            }
        }
    }

    fn heuristic_tool(content: &str) -> (&'static str, Value) {
        let content = content.to_ascii_lowercase();
        if content.contains("type") {
            (
                "type",
                json!({"target": "banana.input", "text": "hello from Banana"}),
            )
        } else if content.contains("click") || content.contains("fly") {
            ("click", json!({"target": "banana.button"}))
        } else if content.contains("scroll") {
            (
                "scroll",
                json!({
                    "target": "banana.viewport",
                    "delta": {"x": 0.0, "y": -120.0, "width": 0.0, "height": 0.0}
                }),
            )
        } else {
            ("list", json!({}))
        }
    }
}

impl LlmProvider for MockProvider {
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        Ok(ModelResponse {
            plan: Self::heuristic(&request.goal),
            rationale: Some("deterministic mock model".into()),
        })
    }
}

impl ChatProvider for MockProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Mock
    }

    fn complete(
        &self,
        request: &ChatRequest,
        cancel: &CancelToken,
    ) -> Result<ChatResponse, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::cancelled().with_provider("mock"));
        }
        if request
            .messages
            .iter()
            .any(|message| !message.images.is_empty())
        {
            return Err(ProviderError::invalid_request(
                "mock provider does not support image input; configure a vision-capable provider/model",
            ));
        }
        let input_chars = request
            .messages
            .iter()
            .filter_map(|message| message.content.as_deref())
            .map(|content| content.chars().count())
            .sum::<usize>();
        if !request.tools.is_empty() {
            let last_role = request.messages.last().map(|message| message.role);
            if last_role == Some(Role::User) {
                let content = request
                    .messages
                    .last()
                    .and_then(|message| message.content.as_deref())
                    .unwrap_or_default();
                let (mut name, mut arguments) = Self::heuristic_tool(content);
                if !request.tools.iter().any(|tool| tool.name == name) {
                    name = request.tools[0].name.as_str();
                    arguments = json!({});
                }
                let arguments_json = arguments.to_string();
                let output_chars = name.chars().count() + arguments_json.chars().count();
                let usage = TokenUsage {
                    input_tokens: (input_chars as u64).max(1),
                    output_tokens: (output_chars as u64).max(1),
                    total_tokens: Some((input_chars + output_chars).max(2) as u64),
                    ..TokenUsage::default()
                };
                let call = ToolCall {
                    id: "mock_call_1".into(),
                    name: name.to_string(),
                    arguments: arguments.clone(),
                    arguments_json: Some(arguments_json.clone()),
                };
                let blocks = vec![ContentBlock::ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    arguments_json,
                }];
                return Ok(ChatResponse::from_blocks(
                    None,
                    Some("mock".into()),
                    blocks,
                    FinishReason::ToolCalls,
                    Some("tool_calls".into()),
                    usage,
                ));
            }
            if last_role == Some(Role::Tool) {
                let text = "mock: completed".to_string();
                let usage = TokenUsage {
                    input_tokens: (input_chars as u64).max(1),
                    output_tokens: (text.chars().count() as u64).max(1),
                    total_tokens: Some((input_chars + text.chars().count()).max(2) as u64),
                    ..TokenUsage::default()
                };
                let blocks = vec![ContentBlock::Text { text }];
                return Ok(ChatResponse::from_blocks(
                    None,
                    Some("mock".into()),
                    blocks,
                    FinishReason::Stop,
                    Some("stop".into()),
                    usage,
                ));
            }
        }
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .and_then(|message| message.content.clone())
            .unwrap_or_default();
        let text = format!("mock: {last_user}");
        let usage = TokenUsage {
            input_tokens: (input_chars as u64).max(1),
            output_tokens: (text.chars().count() as u64).max(1),
            total_tokens: Some((input_chars + text.chars().count()).max(2) as u64),
            ..TokenUsage::default()
        };
        let blocks = vec![ContentBlock::Text { text }];
        Ok(ChatResponse::from_blocks(
            None,
            Some("mock".into()),
            blocks,
            FinishReason::Stop,
            Some("stop".into()),
            usage,
        ))
    }

    fn stream(
        &self,
        request: &ChatRequest,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(StreamEvent) -> Result<(), ProviderError>,
    ) -> Result<ChatResponse, ProviderError> {
        let response = ChatProvider::complete(self, request, cancel)?;
        let chars = response.content.chars().collect::<Vec<_>>();
        for chunk in chars.chunks(8) {
            if cancel.is_cancelled() {
                return Err(ProviderError::cancelled().with_provider("mock"));
            }
            let text = chunk.iter().collect::<String>();
            sink(StreamEvent::TextDelta { index: 0, text })?;
        }
        sink(StreamEvent::Usage {
            usage: response.usage.clone(),
        })?;
        sink(StreamEvent::Finish {
            finish_reason: response.finish_reason.clone(),
            usage: response.usage.clone(),
            response: response.clone(),
        })?;
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ProviderErrorCode;
    use crate::types::{ChatMessage, ToolDefinition};

    fn tool(name: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.into(),
            description: format!("{name} tool"),
            parameters: json!({"type": "object"}),
            strict: None,
        }
    }

    #[test]
    fn mock_model_uses_goal_and_history_boundary() {
        let request = ModelRequest {
            goal: "click banana".into(),
            history: Vec::new(),
            elements: Vec::new(),
            tools: Vec::new(),
            session_id: None,
            preset: Default::default(),
        };
        let response = LlmProvider::complete(&MockProvider, &request).unwrap();
        assert_eq!(
            response.plan.actions,
            vec![AgentAction::click("banana.button")]
        );
    }

    #[test]
    fn mock_chat_provider_is_deterministic() {
        let request = ChatRequest {
            messages: vec![crate::types::ChatMessage::user("hello")],
            ..ChatRequest::default()
        };
        let first = ChatProvider::complete(&MockProvider, &request, &CancelToken::new()).unwrap();
        let second = ChatProvider::complete(&MockProvider, &request, &CancelToken::new()).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.content, "mock: hello");
        assert_eq!(first.finish_reason, FinishReason::Stop);
        let mut chunks = Vec::new();
        let streamed =
            ChatProvider::stream(&MockProvider, &request, &CancelToken::new(), &mut |event| {
                if let StreamEvent::TextDelta { text, .. } = event {
                    chunks.push(text);
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(streamed.content, first.content);
        assert_eq!(chunks.concat(), first.content);
        let cancelled = CancelToken::new();
        cancelled.cancel();
        let error = ChatProvider::complete(&MockProvider, &request, &cancelled).unwrap_err();
        assert_eq!(error.code, ProviderErrorCode::Cancelled);
    }

    #[test]
    fn mock_chat_provider_selects_tool_call_with_tools() {
        let all_tools = vec![tool("list"), tool("click"), tool("type"), tool("scroll")];

        let click_request = ChatRequest {
            messages: vec![ChatMessage::user("click banana.button")],
            tools: all_tools.clone(),
            ..ChatRequest::default()
        };
        let response =
            ChatProvider::complete(&MockProvider, &click_request, &CancelToken::new()).unwrap();
        assert_eq!(response.content, "");
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
        assert_eq!(response.tool_calls.len(), 1);
        let call = &response.tool_calls[0];
        assert_eq!(call.id, "mock_call_1");
        assert_eq!(call.name, "click");
        assert_eq!(call.arguments, json!({"target": "banana.button"}));
        assert_eq!(
            call.arguments_json.as_deref(),
            Some("{\"target\":\"banana.button\"}")
        );
        assert!(response.usage.input_tokens > 0);
        assert!(response.usage.output_tokens > 0);
        assert!(response.usage.total() > 0);

        let cases = [
            (
                "type into the input",
                "type",
                json!({"target": "banana.input", "text": "hello from Banana"}),
            ),
            (
                "fly to the button",
                "click",
                json!({"target": "banana.button"}),
            ),
            (
                "scroll down",
                "scroll",
                json!({
                    "target": "banana.viewport",
                    "delta": {"x": 0.0, "y": -120.0, "width": 0.0, "height": 0.0}
                }),
            ),
            ("inspect the page", "list", json!({})),
        ];
        for (text, expected_name, expected_arguments) in cases {
            let request = ChatRequest {
                messages: vec![ChatMessage::user(text)],
                tools: all_tools.clone(),
                ..ChatRequest::default()
            };
            let response =
                ChatProvider::complete(&MockProvider, &request, &CancelToken::new()).unwrap();
            assert_eq!(response.finish_reason, FinishReason::ToolCalls);
            assert_eq!(response.tool_calls.len(), 1);
            assert_eq!(response.tool_calls[0].name, expected_name);
            assert_eq!(response.tool_calls[0].arguments, expected_arguments);
            assert_eq!(
                response.tool_calls[0].arguments_json.as_deref(),
                Some(expected_arguments.to_string().as_str())
            );
        }

        let fallback_request = ChatRequest {
            messages: vec![ChatMessage::user("scroll down")],
            tools: vec![tool("click")],
            ..ChatRequest::default()
        };
        let fallback =
            ChatProvider::complete(&MockProvider, &fallback_request, &CancelToken::new()).unwrap();
        assert_eq!(fallback.finish_reason, FinishReason::ToolCalls);
        assert_eq!(fallback.tool_calls.len(), 1);
        assert_eq!(fallback.tool_calls[0].name, "click");
        assert_eq!(fallback.tool_calls[0].arguments, json!({}));
        assert_eq!(fallback.tool_calls[0].arguments_json.as_deref(), Some("{}"));
    }

    #[test]
    fn mock_chat_provider_completes_after_tool_message() {
        let request = ChatRequest {
            messages: vec![
                ChatMessage::assistant_tool_calls(
                    None,
                    vec![ToolCall {
                        id: "mock_call_1".into(),
                        name: "click".into(),
                        arguments: json!({"target": "banana.button"}),
                        arguments_json: None,
                    }],
                ),
                ChatMessage::tool("mock_call_1", Some("click".into()), "{\"ok\":true}"),
            ],
            tools: vec![tool("click")],
            ..ChatRequest::default()
        };
        let response =
            ChatProvider::complete(&MockProvider, &request, &CancelToken::new()).unwrap();
        assert_eq!(response.content, "mock: completed");
        assert_eq!(response.finish_reason, FinishReason::Stop);
        assert!(response.tool_calls.is_empty());
        assert!(response.usage.input_tokens > 0);
        assert!(response.usage.output_tokens > 0);
    }
}

#[cfg(test)]
mod image_payload_tests {
    use super::*;
    use crate::types::{ChatMessage, ImagePart};
    #[test]
    fn mock_provider_explicitly_rejects_image_input() {
        let mut message = ChatMessage::user("describe this");
        message.images = vec![ImagePart::new("img-1.png", "image/png", vec![1, 2, 3, 4])];
        let request = crate::types::ChatRequest {
            messages: vec![message],
            ..Default::default()
        };
        let error = crate::provider::ChatProvider::complete(
            &super::MockProvider,
            &request,
            &CancelToken::new(),
        )
        .unwrap_err();
        assert!(
            error.message.contains("does not support image input"),
            "{}",
            error.message
        );
    }
}
