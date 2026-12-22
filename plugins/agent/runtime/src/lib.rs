#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use agent_contracts::{
    AgentAction, AgentEvent, ContextAppendRequest, ContextHistoryRequest, ContextRole,
    ModelRequest, ModelResponse, RunRequest, RunResponse, RuntimeStatus, ToolCall,
    ToolListResponse,
};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};

struct RuntimePlugin {
    host: HostContext,
    last_goal: Option<String>,
}

impl RuntimePlugin {
    fn run(&mut self, request: RunRequest) -> Result<RunResponse, RpcError> {
        self.last_goal = Some(request.goal.clone());
        let context = rpc::imports::agent_context::Client::new(&self.host);
        let model = rpc::imports::agent_model::Client::new(&self.host);
        let tools = rpc::imports::agent_tools::Client::new(&self.host);
        let banana = rpc::imports::ui_agent_banana::Client::new(&self.host);

        let append_user = ContextAppendRequest {
            session_id: request.session_id.clone(),
            role: ContextRole::User,
            content: request.goal.clone(),
        };
        context.append(encode(&append_user)?)?;
        let history_request = ContextHistoryRequest {
            session_id: request.session_id.clone(),
            limit: Some(16),
        };
        let history = serde_json::from_slice::<agent_contracts::ContextHistoryResponse>(
            &context.history(encode(&history_request)?)?,
        )
        .map_err(|error| RpcError::new("BAD_RESPONSE", error.to_string()))?
        .entries;
        let tools_response: ToolListResponse = serde_json::from_slice(&tools.list(b"{}".to_vec())?)
            .map_err(|error| RpcError::new("BAD_RESPONSE", error.to_string()))?;
        let model_request = ModelRequest {
            goal: request.goal.clone(),
            history,
            elements: tools_response.elements.clone(),
            tools: tools_response.tools,
        };
        let response: ModelResponse =
            serde_json::from_slice(&model.complete(encode(&model_request)?)?)
                .map_err(|error| RpcError::new("BAD_RESPONSE", error.to_string()))?;

        let mut events = Vec::new();
        let thinking = AgentEvent::Thinking {
            goal: request.goal.clone(),
        };
        banana.event(encode(&thinking)?)?;
        events.push(thinking);

        for action in &response.plan.actions {
            if let Some(target) = &action.target {
                if let Some(element) = tools_response
                    .elements
                    .iter()
                    .find(|element| &element.id == target)
                {
                    if let Some(bounds) = element.bounds {
                        let event = AgentEvent::Flying {
                            target: bounds.center(),
                            action: action.describe(),
                        };
                        banana.event(encode(&event)?)?;
                        events.push(event);
                    }
                }
            }
            let acting = AgentEvent::Acting {
                action: action.describe(),
            };
            banana.event(encode(&acting)?)?;
            events.push(acting);
            let call = ToolCall {
                name: action.kind.as_str().into(),
                arguments: action.arguments(),
                confirmed: request.confirmed,
            };
            tools.execute(encode(&call)?)?;
        }

        let idle = AgentEvent::Idle;
        banana.event(encode(&idle)?)?;
        events.push(idle);
        let summary = response
            .plan
            .actions
            .iter()
            .map(AgentAction::describe)
            .collect::<Vec<_>>()
            .join("; ");
        let append_assistant = ContextAppendRequest {
            session_id: request.session_id.clone(),
            role: ContextRole::Assistant,
            content: summary,
        };
        context.append(encode(&append_assistant)?)?;
        Ok(RunResponse {
            session_id: request.session_id,
            goal: request.goal,
            rationale: response.rationale,
            actions: response.plan.actions,
            events,
        })
    }
}

impl Plugin for RuntimePlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        Ok(Self {
            host,
            last_goal: None,
        })
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_runtime::PATH {
            return Err(RpcError::new(
                "NOT_FOUND",
                "unknown agent-runtime interface",
            ));
        }
        match request.method.as_str() {
            method if method == rpc::provides::agent_runtime::RUN => {
                let input: RunRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let response = self.run(input)?;
                serde_json::to_vec(&response)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_runtime::STATUS => {
                let status = RuntimeStatus {
                    plugin: "agent-runtime".into(),
                    mode: "mock".into(),
                    last_goal: self.last_goal.clone(),
                };
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-runtime method")),
        }
    }
}

fn encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, RpcError> {
    serde_json::to_vec(value).map_err(|error| RpcError::new("ENCODE", error.to_string()))
}

export_plugin!(RuntimePlugin, "agent-runtime", "0.1.0");
