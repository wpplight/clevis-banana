#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use agent_contracts::{
    AgentEvent, AgentPreset, CancelRequest, CancelResponse, ContextAppendRequest,
    ContextAppendResponse, ContextHistoryRequest, ContextHistoryResponse, RunRequest, RunResponse,
    RunStatus, RuntimeFailure, RuntimeStatus, ToolExecuteRequest, ToolListRequest,
    ToolListResponse, ToolResult, DEFAULT_RUNTIME_MAX_STEPS, DEFAULT_RUNTIME_TIMEOUT_MS,
};
use agent_model::{ChatRequest, ChatResponse};
use agent_runtime::{
    run_agent_loop, BananaPort, ContextPort, ModelPort, PortError, RuntimeCancel, RuntimeConfig,
    RuntimeError, ToolsPort,
};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use serde::Deserialize;

static ACTIVE_RUNS: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
static LAST_GOAL: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn active_runs() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    ACTIVE_RUNS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_goal_state() -> &'static Mutex<Option<String>> {
    LAST_GOAL.get_or_init(|| Mutex::new(None))
}

struct RuntimePlugin {
    host: HostContext,
    config: RuntimeConfig,
    last_goal: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigInput {
    #[serde(default)]
    max_steps: Option<u32>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

fn parse_config(config: &[u8]) -> Result<RuntimeConfig, RpcError> {
    if config.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(RuntimeConfig::default());
    }
    let input: ConfigInput = serde_json::from_slice(config)
        .map_err(|error| RpcError::new("INVALID_CONFIG", error.to_string()))?;
    let config = RuntimeConfig {
        max_steps: input.max_steps.unwrap_or(DEFAULT_RUNTIME_MAX_STEPS),
        timeout_ms: input.timeout_ms.unwrap_or(DEFAULT_RUNTIME_TIMEOUT_MS),
    };
    config
        .validate()
        .map_err(|message| RpcError::new("INVALID_CONFIG", message))?;
    Ok(config)
}

struct ActiveRunGuard {
    session_id: Option<String>,
    flag: Arc<AtomicBool>,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        let Some(session_id) = &self.session_id else {
            return;
        };
        let mut active = active_runs()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let matches = active
            .get(session_id)
            .map(|existing| Arc::ptr_eq(existing, &self.flag))
            .unwrap_or(false);
        if matches {
            active.remove(session_id);
        }
    }
}

fn conflict_response(request: &RunRequest) -> RunResponse {
    RunResponse {
        session_id: request.session_id.clone(),
        goal: request.goal.clone(),
        rationale: None,
        actions: Vec::new(),
        events: Vec::new(),
        preset: request.preset,
        status: RunStatus::Error,
        answer: None,
        steps: 0,
        pending_confirmation: None,
        error: Some(RuntimeFailure {
            code: "CONFLICT".into(),
            message: "an agent run is already active for this session".into(),
            tool: None,
            retryable: true,
        }),
        resumable: true,
    }
}

fn cancel_runs(
    active: &Mutex<HashMap<String, Arc<AtomicBool>>>,
    request: CancelRequest,
) -> CancelResponse {
    let active = active.lock().unwrap_or_else(|error| error.into_inner());
    let active_runs = active.len();
    let cancelled = match &request.session_id {
        Some(session_id) => match active.get(session_id) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        },
        None => {
            for flag in active.values() {
                flag.store(true, Ordering::SeqCst);
            }
            !active.is_empty()
        }
    };
    CancelResponse {
        cancelled,
        session_id: request.session_id,
        active_runs,
    }
}

fn map_rpc_error(error: RpcError) -> PortError {
    PortError::new(error.code, error.message)
}

fn encode_port<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, PortError> {
    serde_json::to_vec(value).map_err(|error| PortError::new("ENCODE", error.to_string()))
}

fn decode_port<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, PortError> {
    serde_json::from_slice(payload)
        .map_err(|error| PortError::new("BAD_RESPONSE", error.to_string()))
}

struct RpcContextPort<'a> {
    host: &'a HostContext,
}

impl ContextPort for RpcContextPort<'_> {
    fn append(
        &mut self,
        request: ContextAppendRequest,
    ) -> Result<ContextAppendResponse, PortError> {
        let client = rpc::imports::agent_context::Client::new(self.host);
        let bytes = client
            .append(encode_port(&request)?)
            .map_err(map_rpc_error)?;
        decode_port(&bytes)
    }

    fn history(
        &mut self,
        request: ContextHistoryRequest,
    ) -> Result<ContextHistoryResponse, PortError> {
        let client = rpc::imports::agent_context::Client::new(self.host);
        let bytes = client
            .history(encode_port(&request)?)
            .map_err(map_rpc_error)?;
        decode_port(&bytes)
    }
}

struct RpcModelPort<'a> {
    host: &'a HostContext,
}

impl ModelPort for RpcModelPort<'_> {
    fn run_chat(&mut self, request: ChatRequest) -> Result<ChatResponse, PortError> {
        let client = rpc::imports::agent_model::Client::new(self.host);
        let bytes = client.run(encode_port(&request)?).map_err(map_rpc_error)?;
        decode_port(&bytes)
    }
}

struct RpcToolsPort<'a> {
    host: &'a HostContext,
}

impl ToolsPort for RpcToolsPort<'_> {
    fn list(&mut self, request: ToolListRequest) -> Result<ToolListResponse, PortError> {
        let client = rpc::imports::agent_tools::Client::new(self.host);
        let bytes = client.list(encode_port(&request)?).map_err(map_rpc_error)?;
        decode_port(&bytes)
    }

    fn execute(&mut self, request: ToolExecuteRequest) -> Result<ToolResult, PortError> {
        let client = rpc::imports::agent_tools::Client::new(self.host);
        let bytes = client
            .execute(encode_port(&request)?)
            .map_err(map_rpc_error)?;
        decode_port(&bytes)
    }
}

struct RpcBananaPort<'a> {
    host: &'a HostContext,
}

impl BananaPort for RpcBananaPort<'_> {
    fn event(&mut self, event: AgentEvent) -> Result<(), PortError> {
        let client = rpc::imports::ui_agent_banana_state::Client::new(self.host);
        client.event(encode_port(&event)?).map_err(map_rpc_error)?;
        Ok(())
    }
}

impl RuntimePlugin {
    fn run(&mut self, request: RunRequest) -> Result<RunResponse, RpcError> {
        let flag = Arc::new(AtomicBool::new(false));
        let guard = if request.session_id.trim().is_empty() {
            ActiveRunGuard {
                session_id: None,
                flag: Arc::new(AtomicBool::new(false)),
            }
        } else {
            let mut active = active_runs()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if active.contains_key(&request.session_id) {
                return Ok(conflict_response(&request));
            }
            active.insert(request.session_id.clone(), Arc::clone(&flag));
            ActiveRunGuard {
                session_id: Some(request.session_id.clone()),
                flag: Arc::clone(&flag),
            }
        };

        if !request.goal.trim().is_empty() {
            *last_goal_state()
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(request.goal.clone());
            self.last_goal = Some(request.goal.clone());
        }

        let result = {
            let mut context_port = RpcContextPort { host: &self.host };
            let mut model_port = RpcModelPort { host: &self.host };
            let mut tools_port = RpcToolsPort { host: &self.host };
            let mut banana_port = RpcBananaPort { host: &self.host };
            let cancel = RuntimeCancel::from_flag(Arc::clone(&flag));
            run_agent_loop(
                &mut context_port,
                &mut model_port,
                &mut tools_port,
                &mut banana_port,
                &self.config,
                request,
                &cancel,
            )
        };
        let response = match result {
            Ok(response) => response,
            Err(RuntimeError::Banana(message)) => {
                return Err(RpcError::new("BANANA_EVENT_ERROR", message));
            }
        };
        drop(guard);
        if !response.goal.trim().is_empty() {
            *last_goal_state()
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(response.goal.clone());
            self.last_goal = Some(response.goal.clone());
        }
        Ok(response)
    }
}

fn encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, RpcError> {
    serde_json::to_vec(value).map_err(|error| RpcError::new("ENCODE", error.to_string()))
}

impl Plugin for RuntimePlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, config: &[u8]) -> Result<Self, RpcError> {
        let config = parse_config(config)?;
        Ok(Self {
            host,
            config,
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
                encode(&response)
            }
            method if method == rpc::provides::agent_runtime::STATUS => {
                let mut tools_port = RpcToolsPort { host: &self.host };
                let unavailable_tools = tools_port
                    .list(ToolListRequest {
                        session_id: Some("banana-singleton".into()),
                        preset: AgentPreset::Banana,
                    })
                    .map(|response| response.unavailable)
                    .unwrap_or_default();
                let status = RuntimeStatus {
                    plugin: "agent-runtime".into(),
                    mode: "agent_loop".into(),
                    last_goal: last_goal_state()
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone()
                        .or_else(|| self.last_goal.clone()),
                    max_steps: self.config.max_steps,
                    timeout_ms: self.config.timeout_ms,
                    unavailable_tools,
                };
                encode(&status)
            }
            method if method == rpc::provides::agent_runtime::CANCEL => {
                let input: CancelRequest = if request.payload.is_empty() {
                    CancelRequest { session_id: None }
                } else {
                    serde_json::from_slice(&request.payload)
                        .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?
                };
                let response = cancel_runs(active_runs(), input);
                encode(&response)
            }
            // E2E concurrency hooks: the Clevis host control loop serves one
            // connection at a time, so a blocking `run` would hide the second
            // runtime pool instance from `cancel`. These helpers start the same
            // `run` on a host async task via `host.invoke_async` and let the
            // caller await its result afterwards, allowing a concurrent cancel.
            "run_async" => {
                let task_id =
                    self.host
                        .invoke_async("/agent/runtime", "run", request.payload.clone())?;
                encode(&serde_json::json!({ "task_id": task_id }))
            }
            "await_run" => {
                #[derive(Deserialize)]
                struct AwaitRunRequest {
                    task_id: u64,
                }
                let input: AwaitRunRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                self.host.await_task(input.task_id)
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-runtime method")),
        }
    }
}

export_plugin!(RuntimePlugin, "agent-runtime", "0.1.0");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_plugin_config_defaults_and_validates() {
        let defaults = parse_config(b"").unwrap();
        assert_eq!(defaults.max_steps, DEFAULT_RUNTIME_MAX_STEPS);
        assert_eq!(defaults.timeout_ms, DEFAULT_RUNTIME_TIMEOUT_MS);
        let whitespace = parse_config(b"  \n\t").unwrap();
        assert_eq!(whitespace.max_steps, DEFAULT_RUNTIME_MAX_STEPS);
        let empty_object = parse_config(b"{}").unwrap();
        assert_eq!(empty_object.timeout_ms, DEFAULT_RUNTIME_TIMEOUT_MS);
        let configured = parse_config(br#"{"max_steps": 3, "timeout_ms": 500}"#).unwrap();
        assert_eq!(configured.max_steps, 3);
        assert_eq!(configured.timeout_ms, 500);
        assert_eq!(
            parse_config(br#"{"max_steps": 0}"#).unwrap_err().code,
            "INVALID_CONFIG"
        );
        assert_eq!(
            parse_config(br#"{"timeout_ms": 0}"#).unwrap_err().code,
            "INVALID_CONFIG"
        );
        assert_eq!(
            parse_config(br#"{"unknown": 1}"#).unwrap_err().code,
            "INVALID_CONFIG"
        );
        assert_eq!(
            parse_config(b"not json").unwrap_err().code,
            "INVALID_CONFIG"
        );
    }

    #[test]
    fn cancel_marks_targeted_and_all_active_runs() {
        let active = Mutex::new(HashMap::new());
        let flag_a = Arc::new(AtomicBool::new(false));
        let flag_b = Arc::new(AtomicBool::new(false));
        {
            let mut map = active.lock().unwrap();
            map.insert("a".into(), Arc::clone(&flag_a));
            map.insert("b".into(), Arc::clone(&flag_b));
        }
        let missing = cancel_runs(
            &active,
            CancelRequest {
                session_id: Some("missing".into()),
            },
        );
        assert!(!missing.cancelled);
        assert_eq!(missing.active_runs, 2);
        assert!(!flag_a.load(Ordering::SeqCst));

        let targeted = cancel_runs(
            &active,
            CancelRequest {
                session_id: Some("a".into()),
            },
        );
        assert!(targeted.cancelled);
        assert_eq!(targeted.session_id.as_deref(), Some("a"));
        assert_eq!(targeted.active_runs, 2);
        assert!(flag_a.load(Ordering::SeqCst));
        assert!(!flag_b.load(Ordering::SeqCst));

        let all = cancel_runs(&active, CancelRequest { session_id: None });
        assert!(all.cancelled);
        assert_eq!(all.active_runs, 2);
        assert!(flag_b.load(Ordering::SeqCst));

        let empty = Mutex::new(HashMap::new());
        assert!(!cancel_runs(&empty, CancelRequest { session_id: None }).cancelled);
    }
}
