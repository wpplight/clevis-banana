use agent_contracts::{AgentAction, ModelRequest, ModelResponse, Plan};

use crate::config::ProviderKind;
use crate::error::ProviderError;
use crate::provider::ChatProvider;
use crate::types::{
    CancelToken, ChatRequest, ChatResponse, ContentBlock, FinishReason, Role, StreamEvent,
    TokenUsage,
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
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .and_then(|message| message.content.clone())
            .unwrap_or_default();
        let text = format!("mock: {last_user}");
        let input_chars = request
            .messages
            .iter()
            .filter_map(|message| message.content.as_deref())
            .map(|content| content.chars().count())
            .sum::<usize>();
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

    #[test]
    fn mock_model_uses_goal_and_history_boundary() {
        let request = ModelRequest {
            goal: "click banana".into(),
            history: Vec::new(),
            elements: Vec::new(),
            tools: Vec::new(),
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
}
