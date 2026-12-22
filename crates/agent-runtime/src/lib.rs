use std::collections::VecDeque;

use agent_context::ContextStore;
use agent_contracts::{
    AgentAction, AgentEvent, ContextAppendRequest, ContextHistoryRequest, ContextRole,
    ModelRequest, RunRequest, RunResponse, ToolCall,
};
use agent_model::{LlmProvider, MockProvider};
use agent_tools::ToolRegistry;
use banana_core::{BananaMachine, BananaState};

#[derive(Default)]
pub struct MockAgentRuntime {
    pub context: ContextStore,
    pub model: MockProvider,
    pub tools: ToolRegistry,
    pub banana: BananaMachine,
    pub event_log: Vec<AgentEvent>,
    pub pending_events: VecDeque<AgentEvent>,
    pub last_goal: Option<String>,
}

impl MockAgentRuntime {
    pub fn run(&mut self, request: RunRequest) -> Result<RunResponse, RuntimeError> {
        self.pending_events.clear();
        self.last_goal = Some(request.goal.clone());
        self.context.append(ContextAppendRequest {
            session_id: request.session_id.clone(),
            role: ContextRole::User,
            content: request.goal.clone(),
        });
        let history = self
            .context
            .history(ContextHistoryRequest {
                session_id: request.session_id.clone(),
                limit: Some(16),
            })
            .entries;
        let tools = self.tools.list()?;
        let response = self.model.complete(&ModelRequest {
            goal: request.goal.clone(),
            history,
            elements: tools.elements.clone(),
            tools: tools.tools.clone(),
        })?;
        self.emit(AgentEvent::Thinking {
            goal: request.goal.clone(),
        });

        for action in &response.plan.actions {
            if let Some(target) = &action.target {
                if let Some(element) = tools.elements.iter().find(|element| &element.id == target) {
                    if let Some(bounds) = element.bounds {
                        let center = bounds.center();
                        self.emit(AgentEvent::Flying {
                            target: center,
                            action: action.describe(),
                        });
                        self.banana
                            .fly_to(center, 0.65, action.describe())
                            .map_err(RuntimeError::State)?;
                        self.banana.tick(0.65);
                    }
                }
            }
            self.emit(AgentEvent::Acting {
                action: action.describe(),
            });
            let call = ToolCall {
                name: action.kind.as_str().into(),
                arguments: action.arguments(),
                confirmed: request.confirmed,
            };
            self.tools.execute(call)?;
            if matches!(self.banana.state(), BananaState::Acting { .. }) {
                self.banana.finish_action().map_err(RuntimeError::State)?;
            } else {
                self.banana
                    .act(action.describe())
                    .map_err(RuntimeError::State)?;
                self.banana.finish_action().map_err(RuntimeError::State)?;
            }
        }

        self.emit(AgentEvent::Idle);
        self.banana.cancel();
        let summary = response
            .plan
            .actions
            .iter()
            .map(AgentAction::describe)
            .collect::<Vec<_>>()
            .join("; ");
        self.context.append(ContextAppendRequest {
            session_id: request.session_id.clone(),
            role: ContextRole::Assistant,
            content: summary,
        });
        Ok(RunResponse {
            session_id: request.session_id,
            goal: request.goal,
            rationale: response.rationale,
            actions: response.plan.actions,
            events: self.event_log.clone(),
        })
    }

    fn emit(&mut self, event: AgentEvent) {
        self.event_log.push(event.clone());
        self.pending_events.push_back(event);
    }

    pub fn next_event(&mut self) -> Option<AgentEvent> {
        self.pending_events.pop_front()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("context error: {0}")]
    Context(String),
    #[error("model error: {0}")]
    Model(String),
    #[error("tool error: {0}")]
    Tool(#[from] agent_tools::ToolError),
    #[error("state error: {0}")]
    State(String),
}

impl From<agent_model::ProviderError> for RuntimeError {
    fn from(error: agent_model::ProviderError) -> Self {
        Self::Model(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_runtime_crosses_all_plugin_boundaries() {
        let mut runtime = MockAgentRuntime::default();
        let response = runtime
            .run(RunRequest {
                session_id: "demo".into(),
                goal: "click banana.button".into(),
                confirmed: false,
            })
            .unwrap();
        assert_eq!(response.actions.len(), 1);
        assert!(response
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Flying { .. })));
        assert!(response
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Acting { .. })));
        assert_eq!(runtime.tools.adapter.list().unwrap().len(), 3);
        let history = runtime.context.history(ContextHistoryRequest {
            session_id: "demo".into(),
            limit: None,
        });
        assert_eq!(history.entries.len(), 2);
    }

    #[test]
    fn typing_requires_explicit_confirmation() {
        let mut runtime = MockAgentRuntime::default();
        let error = runtime
            .run(RunRequest {
                session_id: "demo".into(),
                goal: "type into input".into(),
                confirmed: false,
            })
            .unwrap_err();
        assert!(matches!(
            error,
            RuntimeError::Tool(agent_tools::ToolError::ConfirmationRequired)
        ));
    }
}
