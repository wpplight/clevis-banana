use agent_contracts::{AgentAction, ModelRequest, ModelResponse, Plan};

pub trait LlmProvider {
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError>;
    fn stream(&self, request: &ModelRequest) -> Result<Vec<String>, ProviderError> {
        let response = self.complete(request)?;
        Ok(serde_json::to_string(&response)
            .unwrap_or_default()
            .as_bytes()
            .chunks(32)
            .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
            .collect())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ProviderError(pub String);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_model_uses_goal_and_history_boundary() {
        let request = ModelRequest {
            goal: "click banana".into(),
            history: Vec::new(),
            elements: Vec::new(),
            tools: Vec::new(),
        };
        let response = MockProvider.complete(&request).unwrap();
        assert_eq!(
            response.plan.actions,
            vec![AgentAction::click("banana.button")]
        );
    }
}
