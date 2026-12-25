use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_context::ContextStore;
use agent_contracts::{
    ActionKind, AgentAction, AgentEvent, AgentPreset, ContextAppendRequest, ContextAppendResponse,
    ContextEntry, ContextHistoryRequest, ContextHistoryResponse, ContextRole, ContextToolCall,
    PendingToolCall, Plan, Rect, RunRequest, RunResponse, RunStatus, RuntimeFailure,
    ToolExecuteRequest, ToolListRequest, ToolListResponse, ToolResult, ToolScope, UiElement,
    BANANA_SINGLETON_SESSION_ID, DEFAULT_RUNTIME_MAX_STEPS, DEFAULT_RUNTIME_TIMEOUT_MS,
};
use agent_model::{
    CancelToken, ChatMessage, ChatProvider, ChatRequest, ChatResponse, MockProvider,
    ProviderErrorCode, ReasoningOptions, ToolDefinition,
};
use agent_tools::{ToolCaller, ToolExecutionOptions, ToolRegistry};
use banana_core::{BananaMachine, BananaState};
use serde_json::{json, Map, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortError {
    pub code: String,
    pub message: String,
}

impl PortError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub max_steps: u32,
    pub timeout_ms: u64,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            max_steps: DEFAULT_RUNTIME_MAX_STEPS,
            timeout_ms: DEFAULT_RUNTIME_TIMEOUT_MS,
        }
    }
}

impl RuntimeConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_steps == 0 {
            return Err("max_steps must be greater than 0".into());
        }
        if self.timeout_ms == 0 {
            return Err("timeout_ms must be greater than 0".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct RuntimeCancel {
    flag: Arc<AtomicBool>,
}

impl RuntimeCancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_flag(flag: Arc<AtomicBool>) -> Self {
        Self { flag }
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

pub trait ContextPort {
    fn append(&mut self, request: ContextAppendRequest)
        -> Result<ContextAppendResponse, PortError>;

    fn history(
        &mut self,
        request: ContextHistoryRequest,
    ) -> Result<ContextHistoryResponse, PortError>;
}

pub trait ModelPort {
    fn run_chat(&mut self, request: ChatRequest) -> Result<ChatResponse, PortError>;
}

pub trait ToolsPort {
    fn list(&mut self, request: ToolListRequest) -> Result<ToolListResponse, PortError>;

    fn execute(&mut self, request: ToolExecuteRequest) -> Result<ToolResult, PortError>;
}

pub trait BananaPort {
    fn event(&mut self, event: AgentEvent) -> Result<(), PortError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("banana event error: {0}")]
    Banana(String),
}

pub fn run_agent_loop<C: ContextPort, M: ModelPort, T: ToolsPort, B: BananaPort>(
    context: &mut C,
    model: &mut M,
    tools: &mut T,
    banana: &mut B,
    config: &RuntimeConfig,
    request: RunRequest,
    cancel: &RuntimeCancel,
) -> Result<RunResponse, RuntimeError> {
    if let Err(message) = config.validate() {
        return Ok(structured_response(
            &request,
            RunStatus::Error,
            "INVALID_CONFIG",
            message,
            false,
            false,
        ));
    }
    if request.session_id.trim().is_empty() {
        return Ok(structured_response(
            &request,
            RunStatus::Error,
            "BAD_REQUEST",
            "session_id must not be empty",
            false,
            false,
        ));
    }
    if request.session_id.len() > 256 {
        return Ok(structured_response(
            &request,
            RunStatus::Error,
            "BAD_REQUEST",
            "session_id exceeds 256 bytes",
            false,
            false,
        ));
    }
    let max_steps = request.max_steps.unwrap_or(config.max_steps);
    let timeout_ms = request.timeout_ms.unwrap_or(config.timeout_ms);
    if max_steps == 0 {
        return Ok(structured_response(
            &request,
            RunStatus::Error,
            "BAD_REQUEST",
            "max_steps must be greater than 0",
            false,
            false,
        ));
    }
    if timeout_ms == 0 {
        return Ok(structured_response(
            &request,
            RunStatus::Error,
            "BAD_REQUEST",
            "timeout_ms must be greater than 0",
            false,
            false,
        ));
    }
    if !request.resume && request.goal.trim().is_empty() {
        return Ok(structured_response(
            &request,
            RunStatus::Error,
            "BAD_REQUEST",
            "goal must not be empty when resume=false",
            false,
            false,
        ));
    }
    if request.cancel_pending && !request.resume {
        return Ok(structured_response(
            &request,
            RunStatus::Error,
            "BAD_REQUEST",
            "cancel_pending requires resume=true",
            false,
            false,
        ));
    }
    if request.preset == AgentPreset::Banana && request.session_id != BANANA_SINGLETON_SESSION_ID {
        return Ok(structured_response(
            &request,
            RunStatus::Denied,
            "TOOL_NOT_ALLOWED",
            "preset banana is only allowed for the banana singleton session",
            false,
            false,
        ));
    }
    let Some(deadline) = Instant::now().checked_add(Duration::from_millis(timeout_ms)) else {
        return Ok(structured_response(
            &request,
            RunStatus::Error,
            "BAD_REQUEST",
            "timeout_ms is too large",
            false,
            false,
        ));
    };

    let session_id = request.session_id.clone();
    let preset = request.preset;
    let selection = ModelSelection::from(&request);

    let history = match context.history(ContextHistoryRequest {
        session_id: session_id.clone(),
        limit: None,
    }) {
        Ok(history) => history,
        Err(error) => {
            let state = RunState::new(session_id, request.goal.clone(), preset);
            return fail_with_event(
                banana,
                state,
                RunStatus::Error,
                failure(error.code, error.message, None, true),
                true,
                None,
            );
        }
    };
    let history_entries = history.entries;

    let effective_goal = if !request.goal.trim().is_empty() {
        request.goal.clone()
    } else {
        history_entries
            .iter()
            .rev()
            .find(|entry| entry.role == ContextRole::User)
            .map(|entry| entry.content.clone())
            .unwrap_or_default()
    };

    let pending_calls = pending_tool_calls(&history_entries);
    if request.resume && request.cancel_pending {
        if pending_calls.is_empty() {
            let state = RunState::new(session_id, effective_goal, preset);
            return fail_with_event(
                banana,
                state,
                RunStatus::Error,
                failure(
                    "INVALID_RESUME",
                    "cannot cancel pending confirmation: session has no pending tool calls",
                    None,
                    false,
                ),
                false,
                None,
            );
        }
        for call in &pending_calls {
            let content = serde_json::to_string(&json!({
                "ok": false,
                "error": {
                    "code": "CONFIRMATION_CANCELLED",
                    "message": "pending tool call cancelled by user confirmation",
                }
            }))
            .unwrap_or_else(|_| "{}".into());
            let append = ContextAppendRequest {
                session_id: session_id.clone(),
                role: ContextRole::Tool,
                content,
                preset: Some(preset),
                name: Some(call.name.clone()),
                tool_call_id: Some(call.id.clone()),
                tool_calls: None,
                is_error: Some(true),
                reasoning: None,
                duration_ms: None,

                images: None,
            };
            if let Err(error) = context.append(append) {
                let state = RunState::new(session_id, effective_goal, preset);
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::Error,
                    failure(error.code, error.message, None, true),
                    true,
                    None,
                );
            }
        }
        let state = RunState::new(session_id, effective_goal, preset);
        return fail_with_event(
            banana,
            state,
            RunStatus::Cancelled,
            failure("CANCELLED", "confirmation cancelled by user", None, true),
            true,
            None,
        );
    }
    if request.resume {
        if pending_calls.is_empty() {
            let last_role = history_entries.last().map(|entry| entry.role);
            if history_entries.is_empty()
                || !matches!(last_role, Some(ContextRole::User) | Some(ContextRole::Tool))
            {
                let state = RunState::new(session_id, effective_goal, preset);
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::Error,
                    failure(
                        "INVALID_RESUME",
                        "cannot resume: session has no pending tool call, last user message, or tool result",
                        None,
                        false,
                    ),
                    false,
                    None,
                );
            }
        }
    } else {
        for call in &pending_calls {
            let content = serde_json::to_string(&json!({
                "ok": false,
                "error": {
                    "code": "CONFIRMATION_CANCELLED",
                    "message": "pending tool call abandoned because a new goal was submitted",
                }
            }))
            .unwrap_or_else(|_| "{}".into());
            let append = ContextAppendRequest {
                session_id: session_id.clone(),
                role: ContextRole::Tool,
                content,
                preset: Some(preset),
                name: Some(call.name.clone()),
                tool_call_id: Some(call.id.clone()),
                tool_calls: None,
                is_error: Some(true),
                reasoning: None,
                duration_ms: None,

                images: None,
            };
            if let Err(error) = context.append(append) {
                let state = RunState::new(session_id, effective_goal, preset);
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::Error,
                    failure(error.code, error.message, None, true),
                    true,
                    None,
                );
            }
        }
        let append = ContextAppendRequest {
            session_id: session_id.clone(),
            role: ContextRole::User,
            content: request.goal.clone(),
            preset: Some(preset),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,
            reasoning: None,
            duration_ms: None,
            images: request.images.clone(),
        };
        if let Err(error) = context.append(append) {
            let state = RunState::new(session_id, effective_goal, preset);
            return fail_with_event(
                banana,
                state,
                RunStatus::Error,
                failure(error.code, error.message, None, true),
                true,
                None,
            );
        }
    }

    let mut state = RunState::new(session_id.clone(), effective_goal.clone(), preset);
    emit_event(
        banana,
        &mut state.events,
        AgentEvent::Thinking {
            goal: effective_goal,
            session_id: Some(session_id.clone()),
            preset,
        },
    )?;

    if request.resume && !pending_calls.is_empty() {
        let snapshot = match tools.list(ToolListRequest {
            session_id: Some(session_id.clone()),
            preset,
        }) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::Error,
                    failure(error.code, error.message, None, true),
                    true,
                    None,
                );
            }
        };
        let outcome = {
            let mut executor = ExecuteContext {
                context,
                tools,
                banana,
                deadline,
                cancel,
                session_id: &session_id,
                preset,
                events: &mut state.events,
                actions: &mut state.actions,
            };
            executor.execute_calls(&pending_calls, request.confirmed, &snapshot.elements)?
        };
        match outcome {
            ExecuteOutcome::Completed => {}
            ExecuteOutcome::Paused { pending, error } => {
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::AwaitingConfirmation,
                    error,
                    true,
                    Some(pending),
                );
            }
            ExecuteOutcome::Stopped {
                status,
                pending,
                error,
            } => {
                return fail_with_event(banana, state, status, error, true, pending);
            }
        }
    }

    loop {
        if cancel.is_cancelled() {
            return fail_with_event(
                banana,
                state,
                RunStatus::Cancelled,
                failure("CANCELLED", "run cancelled", None, true),
                true,
                None,
            );
        }
        if Instant::now() >= deadline {
            return fail_with_event(
                banana,
                state,
                RunStatus::Timeout,
                failure("TIMEOUT", "run deadline exceeded", None, true),
                true,
                None,
            );
        }
        if state.steps >= max_steps {
            return fail_with_event(
                banana,
                state,
                RunStatus::MaxSteps,
                failure("MAX_STEPS", "max steps reached", None, true),
                true,
                None,
            );
        }
        let snapshot = match tools.list(ToolListRequest {
            session_id: Some(session_id.clone()),
            preset,
        }) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::Error,
                    failure(error.code, error.message, None, true),
                    true,
                    None,
                );
            }
        };
        let history = match context.history(ContextHistoryRequest {
            session_id: session_id.clone(),
            limit: None,
        }) {
            Ok(history) => history,
            Err(error) => {
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::Error,
                    failure(error.code, error.message, None, true),
                    true,
                    None,
                );
            }
        };
        let chat = build_chat_request(&session_id, preset, &snapshot, &history.entries, &selection);
        state.steps += 1;
        let response = match model.run_chat(chat) {
            Ok(response) => response,
            Err(error) => {
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::Error,
                    failure(error.code, error.message, None, true),
                    true,
                    None,
                );
            }
        };
        if cancel.is_cancelled() {
            return fail_with_event(
                banana,
                state,
                RunStatus::Cancelled,
                failure("CANCELLED", "run cancelled", None, true),
                true,
                None,
            );
        }
        if Instant::now() >= deadline {
            return fail_with_event(
                banana,
                state,
                RunStatus::Timeout,
                failure("TIMEOUT", "run deadline exceeded", None, true),
                true,
                None,
            );
        }
        if let Some(reasoning) = response.reasoning.as_ref() {
            if !reasoning.trim().is_empty() {
                state.rationale = Some(reasoning.clone());
            }
        }
        let calls = extract_tool_calls(&response);
        if calls.is_empty() {
            let content = response.content.trim().to_string();
            if content.is_empty() {
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::Error,
                    failure(
                        "EMPTY_RESPONSE",
                        "model returned an empty response",
                        None,
                        true,
                    ),
                    true,
                    None,
                );
            }
            let append = ContextAppendRequest {
                session_id: session_id.clone(),
                role: ContextRole::Assistant,
                content: content.clone(),
                preset: Some(preset),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                is_error: None,
                reasoning: assistant_reasoning(&response.reasoning),
                duration_ms: None,

                images: None,
            };
            if let Err(error) = context.append(append) {
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::Error,
                    failure(error.code, error.message, None, true),
                    true,
                    None,
                );
            }
            emit_event(
                banana,
                &mut state.events,
                AgentEvent::Idle {
                    session_id: Some(session_id.clone()),
                    preset,
                },
            )?;
            let steps = state.steps;
            return Ok(RunResponse {
                session_id,
                goal: state.goal,
                rationale: state.rationale,
                actions: state.actions,
                events: state.events,
                preset,
                status: RunStatus::Completed,
                answer: Some(content),
                steps,
                pending_confirmation: None,
                error: None,
                resumable: false,
            });
        }
        let append = ContextAppendRequest {
            session_id: session_id.clone(),
            role: ContextRole::Assistant,
            content: response.content.clone(),
            preset: Some(preset),
            name: None,
            tool_call_id: None,
            tool_calls: Some(calls.clone()),
            is_error: None,
            reasoning: assistant_reasoning(&response.reasoning),
            duration_ms: None,

            images: None,
        };
        if let Err(error) = context.append(append) {
            return fail_with_event(
                banana,
                state,
                RunStatus::Error,
                failure(error.code, error.message, None, true),
                true,
                None,
            );
        }
        let outcome = {
            let mut executor = ExecuteContext {
                context,
                tools,
                banana,
                deadline,
                cancel,
                session_id: &session_id,
                preset,
                events: &mut state.events,
                actions: &mut state.actions,
            };
            executor.execute_calls(&calls, request.confirmed, &snapshot.elements)?
        };
        match outcome {
            ExecuteOutcome::Completed => continue,
            ExecuteOutcome::Paused { pending, error } => {
                return fail_with_event(
                    banana,
                    state,
                    RunStatus::AwaitingConfirmation,
                    error,
                    true,
                    Some(pending),
                );
            }
            ExecuteOutcome::Stopped {
                status,
                pending,
                error,
            } => {
                return fail_with_event(banana, state, status, error, true, pending);
            }
        }
    }
}

struct RunState {
    session_id: String,
    goal: String,
    preset: AgentPreset,
    events: Vec<AgentEvent>,
    actions: Vec<AgentAction>,
    steps: u32,
    rationale: Option<String>,
}

impl RunState {
    fn new(session_id: String, goal: String, preset: AgentPreset) -> Self {
        Self {
            session_id,
            goal,
            preset,
            events: Vec::new(),
            actions: Vec::new(),
            steps: 0,
            rationale: None,
        }
    }

    fn into_failure_response(
        self,
        status: RunStatus,
        error: RuntimeFailure,
        resumable: bool,
        pending_confirmation: Option<Vec<PendingToolCall>>,
    ) -> RunResponse {
        RunResponse {
            session_id: self.session_id,
            goal: self.goal,
            rationale: self.rationale,
            actions: self.actions,
            events: self.events,
            preset: self.preset,
            status,
            answer: None,
            steps: self.steps,
            pending_confirmation,
            error: Some(error),
            resumable,
        }
    }
}

enum ExecuteOutcome {
    Completed,
    Paused {
        pending: Vec<PendingToolCall>,
        error: RuntimeFailure,
    },
    Stopped {
        status: RunStatus,
        pending: Option<Vec<PendingToolCall>>,
        error: RuntimeFailure,
    },
}

struct ExecuteContext<'a, C: ContextPort, T: ToolsPort, B: BananaPort> {
    context: &'a mut C,
    tools: &'a mut T,
    banana: &'a mut B,
    deadline: Instant,
    cancel: &'a RuntimeCancel,
    session_id: &'a str,
    preset: AgentPreset,
    events: &'a mut Vec<AgentEvent>,
    actions: &'a mut Vec<AgentAction>,
}

impl<C: ContextPort, T: ToolsPort, B: BananaPort> ExecuteContext<'_, C, T, B> {
    fn execute_calls(
        &mut self,
        calls: &[ContextToolCall],
        confirmed: bool,
        elements: &[UiElement],
    ) -> Result<ExecuteOutcome, RuntimeError> {
        for (index, call) in calls.iter().enumerate() {
            if self.cancel.is_cancelled() {
                return Ok(ExecuteOutcome::Stopped {
                    status: RunStatus::Cancelled,
                    pending: non_empty_pending(calls, index, None),
                    error: failure("CANCELLED", "run cancelled", None, true),
                });
            }
            if Instant::now() >= self.deadline {
                return Ok(ExecuteOutcome::Stopped {
                    status: RunStatus::Timeout,
                    pending: non_empty_pending(calls, index, None),
                    error: failure("TIMEOUT", "run deadline exceeded", None, true),
                });
            }
            let action = action_from_call(call);
            if let Some(action) = action.as_ref() {
                if let Some(target) = action.target.as_deref() {
                    let bounds = elements
                        .iter()
                        .find(|element| element.id == target)
                        .and_then(|element| element.bounds);
                    if let Some(bounds) = bounds {
                        let center = bounds.center();
                        self.emit(AgentEvent::Flying {
                            target: center,
                            action: action.describe(),
                            session_id: Some(self.session_id.to_string()),
                            preset: self.preset,
                        })?;
                    }
                }
                self.emit(AgentEvent::Acting {
                    action: action.describe(),
                    session_id: Some(self.session_id.to_string()),
                    preset: self.preset,
                })?;
            } else if let Some(label) = fallback_action_label(call) {
                self.emit(AgentEvent::Acting {
                    action: label,
                    session_id: Some(self.session_id.to_string()),
                    preset: self.preset,
                })?;
            }
            let remaining_ms = self
                .deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64;
            if remaining_ms == 0 {
                return Ok(ExecuteOutcome::Stopped {
                    status: RunStatus::Timeout,
                    pending: non_empty_pending(calls, index, None),
                    error: failure("TIMEOUT", "run deadline exceeded", None, true),
                });
            }
            let execute_request = ToolExecuteRequest {
                name: call.name.clone(),
                arguments: call.arguments.clone(),
                confirmed,
                session_id: Some(self.session_id.to_string()),
                preset: self.preset,
                timeout_ms: Some(remaining_ms.max(1)),
            };
            let tool_started = Instant::now();
            match self.tools.execute(execute_request) {
                Ok(result) => {
                    let duration_ms =
                        tool_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                    let content = match serde_json::to_string(&result) {
                        Ok(content) => content,
                        Err(error) => {
                            return Ok(ExecuteOutcome::Stopped {
                                status: RunStatus::Error,
                                pending: non_empty_pending(calls, index, None),
                                error: failure(
                                    "ENCODE",
                                    error.to_string(),
                                    Some(call.name.clone()),
                                    true,
                                ),
                            });
                        }
                    };
                    let append = ContextAppendRequest {
                        session_id: self.session_id.to_string(),
                        role: ContextRole::Tool,
                        content,
                        preset: Some(self.preset),
                        name: Some(call.name.clone()),
                        tool_call_id: Some(call.id.clone()),
                        tool_calls: None,
                        is_error: Some(false),
                        reasoning: None,
                        duration_ms: Some(duration_ms),

                        images: None,
                    };
                    if let Err(error) = self.context.append(append) {
                        return Ok(ExecuteOutcome::Stopped {
                            status: RunStatus::Error,
                            pending: non_empty_pending(calls, index, None),
                            error: failure(
                                error.code,
                                error.message,
                                Some(call.name.clone()),
                                true,
                            ),
                        });
                    }
                    if let Some(action) = action {
                        self.actions.push(action);
                    }
                }
                Err(error) => {
                    let PortError { code, message } = error;
                    if code == "CONFIRMATION_REQUIRED" {
                        return Ok(ExecuteOutcome::Paused {
                            pending: pending_from(calls, index, Some(message.as_str())),
                            error: failure(code, message, Some(call.name.clone()), true),
                        });
                    }
                    let duration_ms =
                        tool_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                    let content = serde_json::to_string(&json!({
                        "ok": false,
                        "error": {
                            "code": code.clone(),
                            "message": message.clone(),
                        }
                    }))
                    .unwrap_or_else(|_| "{}".into());
                    let append = ContextAppendRequest {
                        session_id: self.session_id.to_string(),
                        role: ContextRole::Tool,
                        content,
                        preset: Some(self.preset),
                        name: Some(call.name.clone()),
                        tool_call_id: Some(call.id.clone()),
                        tool_calls: None,
                        is_error: Some(true),
                        reasoning: None,
                        duration_ms: Some(duration_ms),

                        images: None,
                    };
                    if let Err(append_error) = self.context.append(append) {
                        return Ok(ExecuteOutcome::Stopped {
                            status: RunStatus::Error,
                            pending: non_empty_pending(calls, index, None),
                            error: failure(
                                append_error.code,
                                append_error.message,
                                Some(call.name.clone()),
                                true,
                            ),
                        });
                    }
                    let status = match code.as_str() {
                        "DENIED" | "TOOL_NOT_ALLOWED" | "PERMISSION_DENIED" => RunStatus::Denied,
                        "CANCELLED" => RunStatus::Cancelled,
                        "TIMEOUT" => RunStatus::Timeout,
                        _ => RunStatus::Error,
                    };
                    return Ok(ExecuteOutcome::Stopped {
                        status,
                        pending: non_empty_pending(calls, index + 1, None),
                        error: failure(code, message, Some(call.name.clone()), true),
                    });
                }
            }
        }
        Ok(ExecuteOutcome::Completed)
    }

    fn emit(&mut self, event: AgentEvent) -> Result<(), RuntimeError> {
        emit_event(&mut *self.banana, &mut *self.events, event)
    }
}

fn emit_event<B: BananaPort>(
    banana: &mut B,
    events: &mut Vec<AgentEvent>,
    event: AgentEvent,
) -> Result<(), RuntimeError> {
    banana
        .event(event.clone())
        .map_err(|error| RuntimeError::Banana(format!("{}: {}", error.code, error.message)))?;
    events.push(event);
    Ok(())
}

fn fail_with_event<B: BananaPort>(
    banana: &mut B,
    mut state: RunState,
    status: RunStatus,
    error: RuntimeFailure,
    resumable: bool,
    pending_confirmation: Option<Vec<PendingToolCall>>,
) -> Result<RunResponse, RuntimeError> {
    let event = AgentEvent::Failed {
        error: format!("{}: {}", error.code, error.message),
        session_id: Some(state.session_id.clone()),
        preset: state.preset,
    };
    emit_event(banana, &mut state.events, event)?;
    Ok(state.into_failure_response(status, error, resumable, pending_confirmation))
}

fn structured_response(
    request: &RunRequest,
    status: RunStatus,
    code: impl Into<String>,
    message: impl Into<String>,
    retryable: bool,
    resumable: bool,
) -> RunResponse {
    RunResponse {
        session_id: request.session_id.clone(),
        goal: request.goal.clone(),
        rationale: None,
        actions: Vec::new(),
        events: Vec::new(),
        preset: request.preset,
        status,
        answer: None,
        steps: 0,
        pending_confirmation: None,
        error: Some(RuntimeFailure {
            code: code.into(),
            message: message.into(),
            tool: None,
            retryable,
        }),
        resumable,
    }
}

fn assistant_reasoning(reasoning: &Option<String>) -> Option<String> {
    reasoning
        .as_ref()
        .filter(|text| !text.trim().is_empty())
        .cloned()
}

fn failure(
    code: impl Into<String>,
    message: impl Into<String>,
    tool: Option<String>,
    retryable: bool,
) -> RuntimeFailure {
    RuntimeFailure {
        code: code.into(),
        message: message.into(),
        tool,
        retryable,
    }
}

fn pending_tool_calls(entries: &[ContextEntry]) -> Vec<ContextToolCall> {
    let mut tail_start = entries.len();
    while tail_start > 0 && entries[tail_start - 1].role == ContextRole::Tool {
        tail_start -= 1;
    }
    if tail_start == 0 {
        return Vec::new();
    }
    let last_non_tool = &entries[tail_start - 1];
    if last_non_tool.role != ContextRole::Assistant {
        return Vec::new();
    }
    let Some(calls) = last_non_tool.tool_calls.as_ref() else {
        return Vec::new();
    };
    if calls.is_empty() {
        return Vec::new();
    }
    let completed: HashSet<&str> = entries[tail_start..]
        .iter()
        .filter_map(|entry| entry.tool_call_id.as_deref())
        .collect();
    calls
        .iter()
        .filter(|call| !completed.contains(call.id.as_str()))
        .cloned()
        .collect()
}

fn pending_from(
    calls: &[ContextToolCall],
    start: usize,
    reason: Option<&str>,
) -> Vec<PendingToolCall> {
    calls
        .get(start..)
        .unwrap_or(&[])
        .iter()
        .map(|call| PendingToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            reason: reason.map(str::to_string),
        })
        .collect()
}

fn non_empty_pending(
    calls: &[ContextToolCall],
    start: usize,
    reason: Option<&str>,
) -> Option<Vec<PendingToolCall>> {
    let pending = pending_from(calls, start, reason);
    if pending.is_empty() {
        None
    } else {
        Some(pending)
    }
}

fn action_from_call(call: &ContextToolCall) -> Option<AgentAction> {
    let kind = match call.name.as_str() {
        "list" => ActionKind::List,
        "click" => ActionKind::Click,
        "type" => ActionKind::Type,
        "scroll" => ActionKind::Scroll,
        "drag" => ActionKind::Drag,
        "screenshot" => ActionKind::Screenshot,
        _ => return None,
    };
    let empty = Map::new();
    let object = match &call.arguments {
        Value::Object(map) => map,
        Value::Null => &empty,
        _ => return None,
    };
    let target = match object.get("target") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return None,
    };
    let text = match object.get("text") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return None,
    };
    let delta = match object.get("delta") {
        None | Some(Value::Null) => None,
        Some(value) => match serde_json::from_value::<Rect>(value.clone()) {
            Ok(rect) => Some(rect),
            Err(_) => return None,
        },
    };
    let to = match object.get("to") {
        None | Some(Value::Null) => None,
        Some(value) => match serde_json::from_value::<Rect>(value.clone()) {
            Ok(rect) => Some(rect),
            Err(_) => return None,
        },
    };
    Some(AgentAction {
        kind,
        target,
        text,
        delta,
        to,
    })
}

fn fallback_action_label(call: &ContextToolCall) -> Option<String> {
    if !call.name.starts_with("clevis.") {
        return None;
    }
    let target = call.arguments.get("target").and_then(Value::as_str);
    Some(match target {
        Some(target) => format!("{} {}", call.name, target),
        None => call.name.clone(),
    })
}

fn extract_tool_calls(response: &ChatResponse) -> Vec<ContextToolCall> {
    if !response.tool_calls.is_empty() {
        return response
            .tool_calls
            .iter()
            .map(|call| ContextToolCall {
                id: call.id.clone(),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            })
            .collect();
    }
    fallback_plan_calls(&response.content).unwrap_or_default()
}

fn fallback_plan_calls(content: &str) -> Option<Vec<ContextToolCall>> {
    let trimmed = strip_code_fence(content.trim());
    if trimmed.is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(trimmed).ok()?;
    let plan_value = match value.get("plan") {
        Some(plan) => plan.clone(),
        None => value,
    };
    let plan: Plan = serde_json::from_value(plan_value).ok()?;
    if plan.actions.is_empty() {
        return None;
    }
    Some(
        plan.actions
            .iter()
            .enumerate()
            .map(|(index, action)| ContextToolCall {
                id: format!("plan_call_{}", index + 1),
                name: action.kind.as_str().to_string(),
                arguments: action.arguments(),
            })
            .collect(),
    )
}

fn strip_code_fence(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = rest.trim_start();
    let rest = rest
        .strip_prefix("json")
        .or_else(|| rest.strip_prefix("JSON"))
        .unwrap_or(rest);
    let rest = rest.trim_start();
    rest.strip_suffix("```").unwrap_or(rest).trim_end()
}

/// Per-run model routing preferences selected in the UI.
///
/// These only affect provider/model/reasoning selection; the model request's
/// system prompt and tool definitions stay frozen for the whole session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ModelSelection {
    provider: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
}

impl ModelSelection {
    fn from(request: &RunRequest) -> Self {
        fn clean(value: &Option<String>) -> Option<String> {
            value
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        }
        Self {
            provider: clean(&request.provider),
            model: clean(&request.model),
            reasoning_effort: clean(&request.reasoning_effort),
        }
    }
}

/// Builds a provider request with a **frozen prefix**:
///
/// * the system prompt is static for the session/preset and never embeds the
///   current UI element snapshot or tool-name list;
/// * tool definitions are serialized in stable name order;
/// * dynamic UI state is accessed through the fixed `list` tool (a stable
///   meta-tool) instead of mutating the system prompt or earlier messages;
/// * conversation history is appended at the tail by the context store, so a
///   later request keeps the earlier system/tools/messages as an exact prefix.
fn build_chat_request(
    session_id: &str,
    preset: AgentPreset,
    snapshot: &ToolListResponse,
    entries: &[ContextEntry],
    selection: &ModelSelection,
) -> ChatRequest {
    let system_prompt = format!(
        "You are the runtime agent for Banana. Use the provided tools step by step to complete the user's goal. When the task is complete, respond with a concise final answer. Do not invent tools or output shell commands. Tools that require approval are handled by the runtime and are never auto-confirmed. Call the `list` tool to inspect the current UI elements before targeting a selector.\n你是 Banana 的 runtime agent，用提供的工具逐步完成任务，完成后给出简洁的最终回答，不要发明工具或输出 shell 命令，需要审批的工具由 runtime 处理，不会自动确认。\nSession: {session_id}\nPreset: {}\n",
        preset.as_str()
    );
    let mut messages = Vec::with_capacity(entries.len() + 1);
    messages.push(ChatMessage::system(system_prompt));
    for entry in entries {
        match entry.role {
            ContextRole::System => messages.push(ChatMessage::system(entry.content.clone())),
            ContextRole::User => {
                let mut message = ChatMessage::user(entry.content.clone());
                if let Some(images) = &entry.images {
                    message.images = images
                        .iter()
                        .map(|image| agent_model::ImagePart {
                            key: image.key.clone(),
                            mime: image.mime.clone(),
                            width: image.width,
                            height: image.height,
                            data: None,
                        })
                        .collect();
                }
                messages.push(message);
            }
            ContextRole::Assistant => {
                if let Some(calls) = entry.tool_calls.as_ref().filter(|calls| !calls.is_empty()) {
                    let tool_calls = calls
                        .iter()
                        .map(|call| agent_model::ToolCall {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                            arguments_json: Some(call.arguments.to_string()),
                        })
                        .collect();
                    let content = if entry.content.is_empty() {
                        None
                    } else {
                        Some(entry.content.clone())
                    };
                    messages.push(ChatMessage::assistant_tool_calls(content, tool_calls));
                } else {
                    messages.push(ChatMessage::assistant(entry.content.clone()));
                }
            }
            ContextRole::Tool => {
                let tool_call_id = entry
                    .tool_call_id
                    .clone()
                    .unwrap_or_else(|| format!("call_{}", entry.sequence));
                let mut message =
                    ChatMessage::tool(tool_call_id, entry.name.clone(), entry.content.clone());
                message.is_error = entry.is_error;
                messages.push(message);
            }
        }
    }
    let mut tools: Vec<ToolDefinition> = snapshot
        .tools
        .iter()
        .map(|tool| ToolDefinition {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool.input_schema.clone(),
            strict: None,
        })
        .collect();
    tools.sort_by(|left, right| left.name.cmp(&right.name));
    let reasoning = selection
        .reasoning_effort
        .as_ref()
        .filter(|effort| !effort.trim().is_empty())
        .map(|effort| ReasoningOptions {
            effort: Some(effort.trim().to_string()),
            ..ReasoningOptions::default()
        });
    ChatRequest {
        provider: selection.provider.clone(),
        model: selection.model.clone(),
        messages,
        tools,
        reasoning,
        session_id: Some(session_id.to_string()),
        preset: Some(preset),
        ..ChatRequest::default()
    }
}

#[derive(Default)]
pub struct MockAgentRuntime {
    pub context: ContextStore,
    pub model: MockProvider,
    pub tools: ToolRegistry,
    pub banana: BananaMachine,
    pub event_log: Vec<AgentEvent>,
    pub pending_events: VecDeque<AgentEvent>,
    pub last_goal: Option<String>,
    pub config: RuntimeConfig,
}

impl MockAgentRuntime {
    pub fn run(&mut self, request: RunRequest) -> Result<RunResponse, RuntimeError> {
        self.pending_events.clear();
        self.last_goal = Some(request.goal.clone());
        let config = self.config.clone();
        let cancel = RuntimeCancel::new();
        let mut context = &mut self.context;
        let mut model = &mut self.model;
        let mut tools = &mut self.tools;
        let mut banana = MockBananaPort {
            machine: &mut self.banana,
            event_log: &mut self.event_log,
            pending_events: &mut self.pending_events,
        };
        run_agent_loop(
            &mut context,
            &mut model,
            &mut tools,
            &mut banana,
            &config,
            request,
            &cancel,
        )
    }

    pub fn next_event(&mut self) -> Option<AgentEvent> {
        self.pending_events.pop_front()
    }
}

struct MockBananaPort<'a> {
    machine: &'a mut BananaMachine,
    event_log: &'a mut Vec<AgentEvent>,
    pending_events: &'a mut VecDeque<AgentEvent>,
}

impl BananaPort for MockBananaPort<'_> {
    fn event(&mut self, event: AgentEvent) -> Result<(), PortError> {
        self.event_log.push(event.clone());
        self.pending_events.push_back(event.clone());
        let result = match &event {
            AgentEvent::Thinking { goal, .. } => self.machine.think(goal.clone()),
            AgentEvent::Flying { target, action, .. } => {
                self.machine.fly_to(*target, 0.65, action.clone())
            }
            AgentEvent::Acting { action, .. } => {
                if matches!(self.machine.state(), BananaState::Flying { .. }) {
                    self.machine.tick(1.0);
                }
                if matches!(self.machine.state(), BananaState::Idle) {
                    self.machine.act(action.clone())
                } else {
                    Ok(())
                }
            }
            AgentEvent::Idle { .. } | AgentEvent::Failed { .. } => {
                self.machine.cancel();
                Ok(())
            }
        };
        result.map_err(|error| PortError::new("STATE_ERROR", error))?;
        Ok(())
    }
}

impl ContextPort for &mut ContextStore {
    fn append(
        &mut self,
        request: ContextAppendRequest,
    ) -> Result<ContextAppendResponse, PortError> {
        Ok((**self).append(request))
    }

    fn history(
        &mut self,
        request: ContextHistoryRequest,
    ) -> Result<ContextHistoryResponse, PortError> {
        Ok((**self).history(request))
    }
}

impl ModelPort for &mut MockProvider {
    fn run_chat(&mut self, request: ChatRequest) -> Result<ChatResponse, PortError> {
        let cancel = CancelToken::new();
        ChatProvider::complete(&**self, &request, &cancel).map_err(|error| {
            let code = if error.code == ProviderErrorCode::Cancelled {
                "CANCELLED"
            } else {
                "MODEL_ERROR"
            };
            PortError::new(code, error.to_string())
        })
    }
}

impl ToolsPort for &mut ToolRegistry {
    fn list(&mut self, request: ToolListRequest) -> Result<ToolListResponse, PortError> {
        let scope = ToolScope::from(&request);
        (**self)
            .list_scoped(&scope)
            .map_err(|error| PortError::new(error.code(), error.to_string()))
    }

    fn execute(&mut self, request: ToolExecuteRequest) -> Result<ToolResult, PortError> {
        let call = request.call();
        let options = ToolExecutionOptions {
            caller: ToolCaller::new("agent-runtime"),
            scope: request.scope(),
            timeout_ms: request.timeout_ms,
            cancel: None,
        };
        (**self)
            .execute_with(call, options)
            .map_err(|error| PortError::new(error.code(), error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_contracts::{Screenshot, ToolAuditOutcome};
    use agent_model::{FinishReason, Role, TokenUsage, ToolCall as ModelToolCall};
    use agent_tools::{AdapterError, AdapterErrorKind, MemoryUiAdapter, UiAutomationAdapter};

    #[derive(Default)]
    struct RecordingBanana {
        events: Vec<AgentEvent>,
    }

    impl BananaPort for RecordingBanana {
        fn event(&mut self, event: AgentEvent) -> Result<(), PortError> {
            self.events.push(event);
            Ok(())
        }
    }

    #[derive(Clone)]
    struct SharedAdapter(Arc<MemoryUiAdapter>);

    impl UiAutomationAdapter for SharedAdapter {
        fn list(&self) -> Result<Vec<UiElement>, AdapterError> {
            self.0.list()
        }

        fn click(&self, target: &str) -> Result<(), AdapterError> {
            self.0.click(target)
        }

        fn type_text(&self, target: &str, text: &str) -> Result<(), AdapterError> {
            self.0.type_text(target, text)
        }

        fn scroll(&self, target: Option<&str>, delta: Rect) -> Result<(), AdapterError> {
            self.0.scroll(target, delta)
        }

        fn drag(&self, target: &str, to: Rect) -> Result<(), AdapterError> {
            self.0.drag(target, to)
        }

        fn screenshot(&self) -> Result<Screenshot, AdapterError> {
            self.0.screenshot()
        }
    }

    struct UnsupportedTypeAdapter {
        inner: MemoryUiAdapter,
    }

    impl UnsupportedTypeAdapter {
        fn demo() -> Self {
            Self {
                inner: MemoryUiAdapter::demo(),
            }
        }
    }

    impl UiAutomationAdapter for UnsupportedTypeAdapter {
        fn list(&self) -> Result<Vec<UiElement>, AdapterError> {
            self.inner.list()
        }

        fn click(&self, target: &str) -> Result<(), AdapterError> {
            self.inner.click(target)
        }

        fn type_text(&self, _target: &str, _text: &str) -> Result<(), AdapterError> {
            Err(AdapterError::new(
                AdapterErrorKind::Unsupported,
                "type_text is unsupported by this adapter",
            ))
        }

        fn scroll(&self, target: Option<&str>, delta: Rect) -> Result<(), AdapterError> {
            self.inner.scroll(target, delta)
        }

        fn drag(&self, target: &str, to: Rect) -> Result<(), AdapterError> {
            self.inner.drag(target, to)
        }

        fn screenshot(&self) -> Result<Screenshot, AdapterError> {
            self.inner.screenshot()
        }
    }

    fn text_chat_response(text: &str) -> ChatResponse {
        ChatResponse {
            id: None,
            model: None,
            content: text.to_string(),
            reasoning: None,
            tool_calls: Vec::new(),
            finish_reason: FinishReason::Stop,
            usage: TokenUsage::default(),
            blocks: Vec::new(),
            raw_finish_reason: None,
        }
    }

    fn tool_chat_response(calls: Vec<(&str, &str, Value)>) -> ChatResponse {
        let tool_calls = calls
            .into_iter()
            .map(|(id, name, arguments)| ModelToolCall {
                id: id.to_string(),
                name: name.to_string(),
                arguments_json: Some(arguments.to_string()),
                arguments,
            })
            .collect::<Vec<_>>();
        ChatResponse {
            id: None,
            model: None,
            content: String::new(),
            reasoning: None,
            tool_calls,
            finish_reason: FinishReason::ToolCalls,
            usage: TokenUsage::default(),
            blocks: Vec::new(),
            raw_finish_reason: None,
        }
    }

    struct ScriptedModelPort {
        responses: VecDeque<Result<ChatResponse, PortError>>,
        requests: Vec<ChatRequest>,
    }

    impl ScriptedModelPort {
        fn new(responses: Vec<Result<ChatResponse, PortError>>) -> Self {
            Self {
                responses: responses.into(),
                requests: Vec::new(),
            }
        }

        fn from_responses(responses: Vec<ChatResponse>) -> Self {
            Self::new(responses.into_iter().map(Ok).collect())
        }
    }

    impl ModelPort for ScriptedModelPort {
        fn run_chat(&mut self, request: ChatRequest) -> Result<ChatResponse, PortError> {
            self.requests.push(request);
            self.responses
                .pop_front()
                .unwrap_or_else(|| Err(PortError::new("MODEL_ERROR", "no scripted response")))
        }
    }

    struct SlowModelPort {
        delay: Duration,
    }

    impl ModelPort for SlowModelPort {
        fn run_chat(&mut self, _request: ChatRequest) -> Result<ChatResponse, PortError> {
            std::thread::sleep(self.delay);
            Ok(text_chat_response("too late"))
        }
    }

    struct CancellingModelPort {
        cancel: RuntimeCancel,
        calls: usize,
    }

    impl ModelPort for CancellingModelPort {
        fn run_chat(&mut self, _request: ChatRequest) -> Result<ChatResponse, PortError> {
            self.calls += 1;
            self.cancel.cancel();
            Ok(text_chat_response("ignored"))
        }
    }

    fn request(session_id: &str, goal: &str) -> RunRequest {
        RunRequest {
            session_id: session_id.to_string(),
            goal: goal.to_string(),
            confirmed: false,
            preset: AgentPreset::Normal,
            max_steps: None,
            timeout_ms: None,
            resume: false,
            cancel_pending: false,
            provider: None,
            model: None,
            reasoning_effort: None,
            images: None,
        }
    }

    fn resume_request(session_id: &str) -> RunRequest {
        RunRequest {
            session_id: session_id.to_string(),
            goal: String::new(),
            confirmed: true,
            preset: AgentPreset::Normal,
            max_steps: None,
            timeout_ms: None,
            resume: true,
            cancel_pending: false,
            provider: None,
            model: None,
            reasoning_effort: None,
            images: None,
        }
    }

    fn history(store: &ContextStore, session_id: &str) -> Vec<ContextEntry> {
        store
            .history(ContextHistoryRequest {
                session_id: session_id.to_string(),
                limit: None,
            })
            .entries
    }

    fn run_loop<M: ModelPort>(
        store: &mut ContextStore,
        model: &mut M,
        registry: &mut ToolRegistry,
        banana: &mut RecordingBanana,
        config: &RuntimeConfig,
        request: RunRequest,
        cancel: &RuntimeCancel,
    ) -> Result<RunResponse, RuntimeError> {
        let mut context_port = &mut *store;
        let mut tools_port = &mut *registry;
        run_agent_loop(
            &mut context_port,
            model,
            &mut tools_port,
            banana,
            config,
            request,
            cancel,
        )
    }

    #[test]
    fn mock_runtime_runs_multi_turn_agent_loop() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut runtime = MockAgentRuntime {
            tools: ToolRegistry::new(Box::new(SharedAdapter(Arc::clone(&adapter)))),
            ..Default::default()
        };
        let response = runtime.run(request("demo", "click banana.button")).unwrap();
        assert_eq!(response.status, RunStatus::Completed);
        assert_eq!(response.session_id, "demo");
        assert_eq!(response.goal, "click banana.button");
        assert_eq!(response.preset, AgentPreset::Normal);
        assert_eq!(response.actions.len(), 1);
        assert_eq!(response.answer.as_deref(), Some("mock: completed"));
        assert_eq!(response.steps, 2);
        assert!(!response.resumable);
        assert!(response.error.is_none());
        assert!(response.pending_confirmation.is_none());
        assert!(response
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Thinking { .. })));
        assert!(response
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Flying { .. })));
        assert!(response
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Acting { .. })));
        assert!(response
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Idle { .. })));
        assert!(response.events.iter().all(|event| {
            event.session_id() == Some("demo") && event.preset() == AgentPreset::Normal
        }));

        let entries = history(&runtime.context, "demo");
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].role, ContextRole::User);
        assert_eq!(entries[0].content, "click banana.button");
        assert_eq!(entries[1].role, ContextRole::Assistant);
        assert_eq!(entries[1].content, "");
        assert_eq!(
            entries[1].tool_calls,
            Some(vec![ContextToolCall {
                id: "mock_call_1".into(),
                name: "click".into(),
                arguments: json!({"target": "banana.button"}),
            }])
        );
        assert_eq!(entries[2].role, ContextRole::Tool);
        assert_eq!(entries[2].name.as_deref(), Some("click"));
        assert_eq!(entries[2].tool_call_id.as_deref(), Some("mock_call_1"));
        assert_eq!(entries[2].is_error, Some(false));
        let tool_result: Value = serde_json::from_str(&entries[2].content).unwrap();
        assert_eq!(tool_result["ok"], true);
        assert_eq!(entries[3].role, ContextRole::Assistant);
        assert_eq!(entries[3].content, "mock: completed");
        assert_eq!(adapter.clicks.lock().unwrap().len(), 1);
        assert_eq!(adapter.clicks.lock().unwrap()[0], "banana.button");
    }

    #[test]
    fn mock_runtime_typing_requires_confirmation_and_resumes() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut runtime = MockAgentRuntime {
            tools: ToolRegistry::new(Box::new(SharedAdapter(Arc::clone(&adapter)))),
            ..Default::default()
        };
        let paused = runtime.run(request("demo", "type into input")).unwrap();
        assert_eq!(paused.status, RunStatus::AwaitingConfirmation);
        assert!(paused.resumable);
        assert!(paused.answer.is_none());
        assert_eq!(paused.steps, 1);
        let failure = paused.error.as_ref().unwrap();
        assert_eq!(failure.code, "CONFIRMATION_REQUIRED");
        assert_eq!(failure.tool.as_deref(), Some("type"));
        assert!(failure.retryable);
        let pending = paused.pending_confirmation.as_ref().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "mock_call_1");
        assert_eq!(pending[0].name, "type");
        assert_eq!(
            pending[0].arguments,
            json!({"target": "banana.input", "text": "hello from Banana"})
        );
        assert!(pending[0].reason.is_some());
        assert!(paused
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Failed { .. })));
        let entries = history(&runtime.context, "demo");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].role, ContextRole::User);
        assert_eq!(entries[1].role, ContextRole::Assistant);
        assert_eq!(entries[1].tool_calls.as_ref().unwrap().len(), 1);
        assert!(entries.iter().all(|entry| entry.role != ContextRole::Tool));
        assert!(adapter.typed.lock().unwrap().is_empty());

        let resumed = runtime.run(resume_request("demo")).unwrap();
        assert_eq!(resumed.status, RunStatus::Completed);
        assert_eq!(resumed.answer.as_deref(), Some("mock: completed"));
        assert_eq!(resumed.goal, "type into input");
        assert_eq!(resumed.steps, 1);
        assert!(resumed
            .actions
            .iter()
            .any(|action| action.kind == ActionKind::Type));
        assert_eq!(adapter.typed.lock().unwrap().len(), 1);
        assert_eq!(adapter.typed.lock().unwrap()[0].0, "banana.input");
        let entries = history(&runtime.context, "demo");
        assert_eq!(entries.len(), 4);
        let tool_entry = entries
            .iter()
            .find(|entry| entry.role == ContextRole::Tool)
            .unwrap();
        assert_eq!(tool_entry.tool_call_id.as_deref(), Some("mock_call_1"));
        assert_eq!(tool_entry.is_error, Some(false));
        assert_eq!(entries[3].role, ContextRole::Assistant);
        assert_eq!(entries[3].content, "mock: completed");
    }

    #[test]
    fn pending_confirmation_can_be_cancelled_with_cancel_pending() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut runtime = MockAgentRuntime {
            tools: ToolRegistry::new(Box::new(SharedAdapter(Arc::clone(&adapter)))),
            ..Default::default()
        };
        let paused = runtime.run(request("demo", "type into input")).unwrap();
        assert_eq!(paused.status, RunStatus::AwaitingConfirmation);
        assert_eq!(paused.pending_confirmation.as_ref().unwrap().len(), 1);

        let cancelled = runtime
            .run(RunRequest {
                session_id: "demo".into(),
                goal: String::new(),
                confirmed: false,
                preset: AgentPreset::Normal,
                max_steps: None,
                timeout_ms: None,
                resume: true,
                cancel_pending: true,
                provider: None,
                model: None,
                reasoning_effort: None,

                images: None,
            })
            .unwrap();
        assert_eq!(cancelled.status, RunStatus::Cancelled);
        assert!(cancelled.resumable);
        assert!(cancelled.pending_confirmation.is_none());
        let failure = cancelled.error.as_ref().unwrap();
        assert_eq!(failure.code, "CANCELLED");
        assert!(cancelled
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Failed { .. })));
        assert!(adapter.typed.lock().unwrap().is_empty());
        let entries = history(&runtime.context, "demo");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2].role, ContextRole::Tool);
        assert_eq!(entries[2].tool_call_id.as_deref(), Some("mock_call_1"));
        assert_eq!(entries[2].is_error, Some(true));
        let tool_error: Value = serde_json::from_str(&entries[2].content).unwrap();
        assert_eq!(tool_error["error"]["code"], "CONFIRMATION_CANCELLED");

        // The session is usable again after the cancellation.
        let next = runtime.run(request("demo", "click banana.button")).unwrap();
        assert_eq!(next.status, RunStatus::Completed);
        assert_eq!(next.answer.as_deref(), Some("mock: completed"));
        assert_eq!(adapter.clicks.lock().unwrap().len(), 1);
    }

    #[test]
    fn partial_confirmation_pauses_at_type_and_resumes() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut registry = ToolRegistry::new(Box::new(SharedAdapter(Arc::clone(&adapter))));
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::from_responses(vec![
            tool_chat_response(vec![
                ("c1", "click", json!({"target": "banana.button"})),
                (
                    "c2",
                    "type",
                    json!({"target": "banana.input", "text": "hello"}),
                ),
            ]),
            text_chat_response("all done"),
        ]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let paused = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("s-partial", "click and type"),
            &cancel,
        )
        .unwrap();
        assert_eq!(paused.status, RunStatus::AwaitingConfirmation);
        assert_eq!(paused.steps, 1);
        assert_eq!(paused.actions.len(), 1);
        assert_eq!(paused.actions[0].kind, ActionKind::Click);
        let pending = paused.pending_confirmation.as_ref().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "c2");
        assert_eq!(pending[0].name, "type");
        assert_eq!(paused.error.as_ref().unwrap().code, "CONFIRMATION_REQUIRED");
        assert_eq!(model.requests.len(), 1);
        let entries = history(&store, "s-partial");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2].role, ContextRole::Tool);
        assert_eq!(entries[2].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(entries[2].is_error, Some(false));
        assert!(!entries
            .iter()
            .any(|entry| entry.tool_call_id.as_deref() == Some("c2")));
        assert_eq!(adapter.clicks.lock().unwrap().len(), 1);
        assert!(adapter.typed.lock().unwrap().is_empty());

        let resumed = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            resume_request("s-partial"),
            &cancel,
        )
        .unwrap();
        assert_eq!(resumed.status, RunStatus::Completed);
        assert_eq!(resumed.answer.as_deref(), Some("all done"));
        assert_eq!(resumed.steps, 1);
        assert!(resumed
            .actions
            .iter()
            .any(|action| action.kind == ActionKind::Type));
        assert_eq!(model.requests.len(), 2);
        assert_eq!(adapter.typed.lock().unwrap().len(), 1);
        let entries = history(&store, "s-partial");
        let c1 = entries
            .iter()
            .find(|entry| entry.tool_call_id.as_deref() == Some("c1"))
            .unwrap();
        let c2 = entries
            .iter()
            .find(|entry| entry.tool_call_id.as_deref() == Some("c2"))
            .unwrap();
        assert_eq!(c1.is_error, Some(false));
        assert_eq!(c2.is_error, Some(false));
        assert_eq!(entries.last().unwrap().role, ContextRole::Assistant);
        assert_eq!(entries.last().unwrap().content, "all done");
    }

    #[test]
    fn real_multi_turn_loop_replays_tool_calls_into_next_model_request() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut registry = ToolRegistry::new(Box::new(SharedAdapter(Arc::clone(&adapter))));
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::from_responses(vec![
            tool_chat_response(vec![("c1", "click", json!({"target": "banana.button"}))]),
            text_chat_response("done"),
        ]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("s-multi", "click banana.button"),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Completed);
        assert_eq!(response.answer.as_deref(), Some("done"));
        assert_eq!(response.actions.len(), 1);
        assert_eq!(response.steps, 2);
        assert_eq!(model.requests.len(), 2);
        assert!(banana.events.iter().all(|event| {
            event.session_id() == Some("s-multi") && event.preset() == AgentPreset::Normal
        }));
        assert!(banana
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Flying { .. })));
        assert!(banana
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Acting { .. })));
        assert!(banana
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Idle { .. })));
        let second = &model.requests[1];
        assert_eq!(second.session_id.as_deref(), Some("s-multi"));
        assert_eq!(second.preset, Some(AgentPreset::Normal));
        assert_eq!(second.tools.len(), 6);
        assert!(second.response_format.is_none());
        let system = second.messages.first().unwrap();
        assert_eq!(system.role, Role::System);
        let system_text = system.content.as_deref().unwrap();
        assert!(system_text.contains("Session: s-multi"));
        assert!(system_text.contains("Preset: normal"));
        assert!(!system_text.contains("Available tools:"));
        assert!(!system_text.contains("UI elements (JSON):"));
        assert!(system_text.contains("`list` tool"));
        let assistant_call = second
            .messages
            .iter()
            .find(|message| message.role == Role::Assistant)
            .unwrap();
        assert_eq!(assistant_call.tool_calls.len(), 1);
        assert_eq!(assistant_call.tool_calls[0].id, "c1");
        assert_eq!(assistant_call.tool_calls[0].name, "click");
        assert_eq!(
            assistant_call.tool_calls[0].arguments,
            json!({"target": "banana.button"})
        );
        let tool_message = second
            .messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .unwrap();
        assert_eq!(tool_message.tool_call_id.as_deref(), Some("c1"));
        assert_eq!(tool_message.name.as_deref(), Some("click"));
        assert!(tool_message
            .content
            .as_deref()
            .unwrap()
            .contains("\"ok\":true"));
        let entries = history(&store, "s-multi");
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].role, ContextRole::User);
        assert_eq!(entries[1].role, ContextRole::Assistant);
        assert_eq!(entries[1].tool_calls.as_ref().unwrap()[0].id, "c1");
        assert_eq!(entries[2].role, ContextRole::Tool);
        assert_eq!(entries[3].role, ContextRole::Assistant);
        assert_eq!(entries[3].content, "done");

        // Provider reasoning stays a separate field on both assistant steps
        // and never leaks into the answer content replayed to providers.
        let second = &model.requests[1];
        let assistant_call = second
            .messages
            .iter()
            .find(|message| message.role == Role::Assistant)
            .unwrap();
        assert!(assistant_call
            .content
            .as_deref()
            .unwrap_or_default()
            .is_empty());
        assert_eq!(assistant_call.reasoning, None);
    }

    #[test]
    fn reasoning_and_tool_duration_persist_separately_from_content() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut registry = ToolRegistry::new(Box::new(SharedAdapter(adapter)));
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut tool_response = tool_chat_response(vec![("c1", "list", json!({}))]);
        tool_response.reasoning = Some("step one thinking".into());
        let mut final_response = text_chat_response("answer body");
        final_response.reasoning = Some("final thinking".into());
        let mut model = ScriptedModelPort::from_responses(vec![tool_response, final_response]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("s-reason", "list then answer"),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Completed);
        let entries = history(&store, "s-reason");
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].role, ContextRole::User);
        assert_eq!(entries[0].reasoning, None);
        assert_eq!(entries[1].role, ContextRole::Assistant);
        assert_eq!(entries[1].content, "");
        assert_eq!(entries[1].reasoning.as_deref(), Some("step one thinking"));
        assert!(!entries[1].content.contains("step one thinking"));
        assert_eq!(entries[2].role, ContextRole::Tool);
        assert_eq!(entries[2].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(entries[2].reasoning, None);
        assert!(entries[2].duration_ms.is_some());
        assert_eq!(entries[3].role, ContextRole::Assistant);
        assert_eq!(entries[3].content, "answer body");
        assert_eq!(entries[3].reasoning.as_deref(), Some("final thinking"));
        assert!(!entries[3].content.contains("final thinking"));
    }

    #[test]
    fn missing_target_is_denied_and_recorded_as_tool_error() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut registry = ToolRegistry::new(Box::new(SharedAdapter(adapter)));
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::from_responses(vec![tool_chat_response(vec![(
            "c1",
            "click",
            json!({"target": "banana.missing"}),
        )])]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("s-denied", "click missing"),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Denied);
        assert!(response.resumable);
        let failure = response.error.as_ref().unwrap();
        assert_eq!(failure.code, "DENIED");
        assert_eq!(failure.tool.as_deref(), Some("click"));
        assert!(failure.retryable);
        assert!(response
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Failed { .. })));
        let entries = history(&store, "s-denied");
        let tool_entry = entries
            .iter()
            .find(|entry| entry.role == ContextRole::Tool)
            .unwrap();
        assert_eq!(tool_entry.is_error, Some(true));
        assert_eq!(tool_entry.tool_call_id.as_deref(), Some("c1"));
        let body: Value = serde_json::from_str(&tool_entry.content).unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"]["code"], "DENIED");
    }

    #[test]
    fn clevis_tools_are_not_allowed_in_normal_preset() {
        let mut registry = ToolRegistry::default();
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::from_responses(vec![tool_chat_response(vec![(
            "c1",
            "clevis.discover",
            json!({"query": "agent"}),
        )])]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("s-normal", "discover services"),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Denied);
        let failure = response.error.as_ref().unwrap();
        assert_eq!(failure.code, "TOOL_NOT_ALLOWED");
        assert_eq!(failure.tool.as_deref(), Some("clevis.discover"));
        assert!(response.resumable);
        let entries = history(&store, "s-normal");
        let tool_entry = entries
            .iter()
            .find(|entry| entry.role == ContextRole::Tool)
            .unwrap();
        assert_eq!(tool_entry.is_error, Some(true));
        let body: Value = serde_json::from_str(&tool_entry.content).unwrap();
        assert_eq!(body["error"]["code"], "TOOL_NOT_ALLOWED");
    }

    #[test]
    fn banana_preset_requires_singleton_session() {
        let mut registry = ToolRegistry::default();
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut model =
            ScriptedModelPort::from_responses(vec![text_chat_response("should not run")]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let mut req = request("s-other", "do something");
        req.preset = AgentPreset::Banana;
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            req,
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Denied);
        assert_eq!(response.session_id, "s-other");
        assert_eq!(response.goal, "do something");
        assert_eq!(response.preset, AgentPreset::Banana);
        assert!(!response.resumable);
        let failure = response.error.as_ref().unwrap();
        assert_eq!(failure.code, "TOOL_NOT_ALLOWED");
        assert!(failure.tool.is_none());
        assert!(!failure.retryable);
        assert!(response.events.is_empty());
        assert!(model.requests.is_empty());
        assert!(banana.events.is_empty());
        assert!(history(&store, "s-other").is_empty());
    }

    #[test]
    fn banana_singleton_exposes_gateway_tools_and_surfaces_gateway_unavailable() {
        let registry = ToolRegistry::default();
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::from_responses(vec![tool_chat_response(vec![(
            "c1",
            "clevis.discover",
            json!({"query": "agent"}),
        )])]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let mut req = request(BANANA_SINGLETON_SESSION_ID, "discover services");
        req.preset = AgentPreset::Banana;
        let mut registry = registry;
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            req,
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Error);
        let failure = response.error.as_ref().unwrap();
        assert_eq!(failure.code, "GATEWAY_UNAVAILABLE");
        assert_eq!(failure.tool.as_deref(), Some("clevis.discover"));
        assert!(failure.retryable);
        assert!(response.resumable);
        assert!(
            failure.message.contains("missing dependency"),
            "{}",
            failure.message
        );
        assert_eq!(model.requests.len(), 1);
        // A missing gateway withholds clevis.* tools from the banana model
        // catalog; only the ordinary UI tools remain exposed.
        assert_eq!(model.requests[0].tools.len(), 6);
        assert!(model.requests[0]
            .tools
            .iter()
            .all(|tool| !tool.name.starts_with("clevis.")));
        let audit = registry.all_audit_events();
        assert!(audit.iter().any(|event| {
            event.session_id.as_deref() == Some(BANANA_SINGLETON_SESSION_ID)
                && event.preset == AgentPreset::Banana
                && event.tool == "clevis.discover"
                && event.outcome == ToolAuditOutcome::Error
        }));
        let entries = history(&store, BANANA_SINGLETON_SESSION_ID);
        let tool_entry = entries
            .iter()
            .find(|entry| entry.role == ContextRole::Tool)
            .unwrap();
        assert_eq!(tool_entry.is_error, Some(true));
        let body: Value = serde_json::from_str(&tool_entry.content).unwrap();
        assert_eq!(body["error"]["code"], "GATEWAY_UNAVAILABLE");
    }

    #[test]
    fn unsupported_adapter_error_is_reported() {
        let mut registry = ToolRegistry::new(Box::new(UnsupportedTypeAdapter::demo()));
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::from_responses(vec![tool_chat_response(vec![(
            "c1",
            "type",
            json!({"target": "banana.input", "text": "hello"}),
        )])]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let mut req = request("s-unsupported", "type into input");
        req.confirmed = true;
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            req,
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Error);
        let failure = response.error.as_ref().unwrap();
        assert_eq!(failure.code, "UNSUPPORTED");
        assert_eq!(failure.tool.as_deref(), Some("type"));
        assert!(response.resumable);
        let entries = history(&store, "s-unsupported");
        let tool_entry = entries
            .iter()
            .find(|entry| entry.role == ContextRole::Tool)
            .unwrap();
        assert_eq!(tool_entry.is_error, Some(true));
        let body: Value = serde_json::from_str(&tool_entry.content).unwrap();
        assert_eq!(body["error"]["code"], "UNSUPPORTED");
    }

    #[test]
    fn sessions_are_isolated_in_shared_runtime() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut runtime = MockAgentRuntime {
            tools: ToolRegistry::new(Box::new(SharedAdapter(Arc::clone(&adapter)))),
            ..Default::default()
        };
        let first = runtime.run(request("s1", "click banana.button")).unwrap();
        assert_eq!(first.status, RunStatus::Completed);
        let s1_before = history(&runtime.context, "s1");
        assert_eq!(s1_before.len(), 4);
        assert!(s1_before.iter().all(|entry| entry.session_id == "s1"));

        let second = runtime.run(request("s2", "scroll down")).unwrap();
        assert_eq!(second.status, RunStatus::Completed);
        let s1_after = history(&runtime.context, "s1");
        assert_eq!(s1_after, s1_before);
        let s2 = history(&runtime.context, "s2");
        assert_eq!(s2.len(), 4);
        assert!(s2.iter().all(|entry| entry.session_id == "s2"));
        assert!(!s2
            .iter()
            .any(|entry| entry.content.contains("banana.button")));
        assert!(s2.iter().any(|entry| entry.content.contains("scroll")));
        assert_eq!(adapter.clicks.lock().unwrap().len(), 1);
        assert_eq!(adapter.scrolls.lock().unwrap().len(), 1);
    }

    #[test]
    fn max_steps_stops_and_resume_continues() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut registry = ToolRegistry::new(Box::new(SharedAdapter(adapter)));
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::from_responses(vec![
            tool_chat_response(vec![("c1", "list", json!({}))]),
            tool_chat_response(vec![("c2", "list", json!({}))]),
            text_chat_response("final answer"),
        ]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let mut first_request = request("s-steps", "list stuff");
        first_request.max_steps = Some(2);
        let first = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            first_request,
            &cancel,
        )
        .unwrap();
        assert_eq!(first.status, RunStatus::MaxSteps);
        assert_eq!(first.error.as_ref().unwrap().code, "MAX_STEPS");
        assert_eq!(first.steps, 2);
        assert!(first.resumable);
        assert_eq!(model.requests.len(), 2);
        assert!(first
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Failed { .. })));
        let entries = history(&store, "s-steps");
        let tool_entries = entries
            .iter()
            .filter(|entry| entry.role == ContextRole::Tool)
            .collect::<Vec<_>>();
        assert_eq!(tool_entries.len(), 2);
        assert_eq!(tool_entries[0].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(tool_entries[1].tool_call_id.as_deref(), Some("c2"));

        let second = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            RunRequest {
                goal: String::new(),
                resume: true,
                ..request("s-steps", "")
            },
            &cancel,
        )
        .unwrap();
        assert_eq!(second.status, RunStatus::Completed);
        assert_eq!(second.answer.as_deref(), Some("final answer"));
        assert_eq!(second.steps, 1);
        assert_eq!(second.goal, "list stuff");
        assert_eq!(model.requests.len(), 3);
    }

    #[test]
    fn slow_model_times_out() {
        let mut store = ContextStore::default();
        let mut registry = ToolRegistry::default();
        let mut banana = RecordingBanana::default();
        let mut model = SlowModelPort {
            delay: Duration::from_millis(60),
        };
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let mut req = request("s-timeout", "slow task");
        req.timeout_ms = Some(20);
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            req,
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Timeout);
        let failure = response.error.as_ref().unwrap();
        assert_eq!(failure.code, "TIMEOUT");
        assert!(failure.retryable);
        assert!(response.resumable);
        assert!(response.answer.is_none());
        let entries = history(&store, "s-timeout");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].role, ContextRole::User);
    }

    #[test]
    fn cancellation_during_model_call_stops_before_persisting_answer() {
        let mut store = ContextStore::default();
        let mut registry = ToolRegistry::default();
        let mut banana = RecordingBanana::default();
        let cancel = RuntimeCancel::new();
        let mut model = CancellingModelPort {
            cancel: cancel.clone(),
            calls: 0,
        };
        let config = RuntimeConfig::default();
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("s-cancel", "click banana.button"),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Cancelled);
        assert_eq!(response.error.as_ref().unwrap().code, "CANCELLED");
        assert!(response.resumable);
        assert!(response.answer.is_none());
        assert_eq!(model.calls, 1);
        let entries = history(&store, "s-cancel");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].role, ContextRole::User);
    }

    #[test]
    fn pre_cancelled_run_never_calls_model() {
        let mut store = ContextStore::default();
        let mut registry = ToolRegistry::default();
        let mut banana = RecordingBanana::default();
        let cancel = RuntimeCancel::new();
        cancel.cancel();
        let mut model = ScriptedModelPort::from_responses(vec![text_chat_response("never")]);
        let config = RuntimeConfig::default();
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("s-pre", "click banana.button"),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Cancelled);
        assert_eq!(response.error.as_ref().unwrap().code, "CANCELLED");
        assert!(response.resumable);
        assert!(model.requests.is_empty());
    }

    #[test]
    fn model_error_is_resumable_without_duplicating_user_goal() {
        let mut store = ContextStore::default();
        let mut registry = ToolRegistry::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::new(vec![
            Err(PortError::new("MODEL_ERROR", "transient")),
            Ok(text_chat_response("recovered")),
        ]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let first = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("s-retry", "click banana.button"),
            &cancel,
        )
        .unwrap();
        assert_eq!(first.status, RunStatus::Error);
        assert_eq!(first.error.as_ref().unwrap().code, "MODEL_ERROR");
        assert!(first.resumable);
        let entries = history(&store, "s-retry");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].role, ContextRole::User);

        let second = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            resume_request("s-retry"),
            &cancel,
        )
        .unwrap();
        assert_eq!(second.status, RunStatus::Completed);
        assert_eq!(second.answer.as_deref(), Some("recovered"));
        assert_eq!(second.goal, "click banana.button");
        let entries = history(&store, "s-retry");
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.role == ContextRole::User)
                .count(),
            1
        );
        assert_eq!(entries[1].role, ContextRole::Assistant);
        assert_eq!(entries[1].content, "recovered");
    }

    #[test]
    fn new_goal_abandons_pending_confirmation() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut runtime = MockAgentRuntime {
            tools: ToolRegistry::new(Box::new(SharedAdapter(Arc::clone(&adapter)))),
            ..Default::default()
        };
        let paused = runtime.run(request("demo", "type into input")).unwrap();
        assert_eq!(paused.status, RunStatus::AwaitingConfirmation);
        let next = runtime.run(request("demo", "list")).unwrap();
        assert_eq!(next.status, RunStatus::Completed);
        assert!(next
            .actions
            .iter()
            .any(|action| action.kind == ActionKind::List));
        let entries = history(&runtime.context, "demo");
        let abandoned = entries
            .iter()
            .find(|entry| {
                entry.role == ContextRole::Tool
                    && entry.is_error == Some(true)
                    && entry.tool_call_id.as_deref() == Some("mock_call_1")
            })
            .unwrap();
        let body: Value = serde_json::from_str(&abandoned.content).unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"]["code"], "CONFIRMATION_CANCELLED");
        assert_eq!(
            body["error"]["message"],
            "pending tool call abandoned because a new goal was submitted"
        );
        assert_eq!(entries.len(), 7);
        assert_eq!(entries[3].role, ContextRole::User);
        assert_eq!(entries[3].content, "list");
        assert_eq!(entries[6].role, ContextRole::Assistant);
        assert_eq!(entries[6].content, "mock: completed");
    }

    #[test]
    fn text_json_plan_falls_back_to_tool_calls() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut registry = ToolRegistry::new(Box::new(SharedAdapter(Arc::clone(&adapter))));
        let mut store = ContextStore::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::from_responses(vec![
            text_chat_response(
                "```json\n{\"plan\":{\"actions\":[{\"kind\":\"click\",\"target\":\"banana.button\"}]}}\n```",
            ),
            text_chat_response("fallback done"),
        ]);
        let config = RuntimeConfig::default();
        let cancel = RuntimeCancel::new();
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("s-plan", "click the button"),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Completed);
        assert_eq!(response.answer.as_deref(), Some("fallback done"));
        assert_eq!(response.actions.len(), 1);
        assert_eq!(response.actions[0].kind, ActionKind::Click);
        assert_eq!(response.steps, 2);
        assert_eq!(adapter.clicks.lock().unwrap().len(), 1);
        let entries = history(&store, "s-plan");
        assert_eq!(entries.len(), 4);
        let calls = entries[1].tool_calls.as_ref().unwrap();
        assert_eq!(calls[0].id, "plan_call_1");
        assert_eq!(calls[0].name, "click");
        assert_eq!(calls[0].arguments["target"], "banana.button");
        assert_eq!(entries[2].role, ContextRole::Tool);
        assert_eq!(entries[2].tool_call_id.as_deref(), Some("plan_call_1"));
        assert_eq!(model.requests.len(), 2);
        assert!(model.requests[1].messages.iter().any(|message| {
            message.role == Role::Tool && message.tool_call_id.as_deref() == Some("plan_call_1")
        }));
    }

    #[test]
    fn request_validation_rejects_bad_inputs_without_touching_ports() {
        let mut store = ContextStore::default();
        let mut registry = ToolRegistry::default();
        let mut banana = RecordingBanana::default();
        let mut model = ScriptedModelPort::from_responses(vec![text_chat_response("never")]);
        let cancel = RuntimeCancel::new();

        let invalid_config = RuntimeConfig {
            max_steps: 0,
            timeout_ms: 10,
        };
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &invalid_config,
            request("demo", "click"),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Error);
        assert_eq!(response.error.as_ref().unwrap().code, "INVALID_CONFIG");
        assert!(!response.resumable);
        assert!(response.events.is_empty());

        let config = RuntimeConfig::default();
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            RunRequest {
                cancel_pending: true,
                ..request("demo", "click")
            },
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Error);
        assert_eq!(response.error.as_ref().unwrap().code, "BAD_REQUEST");
        assert!(!response.resumable);
        assert!(response.events.is_empty());

        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            RunRequest {
                cancel_pending: true,
                ..resume_request("empty-session")
            },
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Error);
        assert_eq!(response.error.as_ref().unwrap().code, "INVALID_RESUME");
        assert!(!response.resumable);
        assert!(response
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::Failed { .. })));
        assert!(model.requests.is_empty());
        banana.events.clear();
        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("", "click"),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.error.as_ref().unwrap().code, "BAD_REQUEST");

        let response = run_loop(
            &mut store,
            &mut model,
            &mut registry,
            &mut banana,
            &config,
            request("demo", "   "),
            &cancel,
        )
        .unwrap();
        assert_eq!(response.status, RunStatus::Error);
        assert_eq!(response.error.as_ref().unwrap().code, "BAD_REQUEST");
        assert!(model.requests.is_empty());
        assert!(banana.events.is_empty());
        assert!(history(&store, "demo").is_empty());
    }

    #[test]
    fn model_request_prefix_is_frozen_across_snapshots_and_turns() {
        let adapter = Arc::new(MemoryUiAdapter::demo());
        let mut registry = ToolRegistry::new(Box::new(SharedAdapter(Arc::clone(&adapter))));
        let mut tools_port = &mut registry;
        let snapshot_a = tools_port
            .list(ToolListRequest {
                session_id: Some("s-prefix".into()),
                preset: AgentPreset::Normal,
            })
            .unwrap();
        let mut snapshot_b = snapshot_a.clone();
        snapshot_b.elements.push(UiElement {
            id: "demo.extra".into(),
            label: "Extra".into(),
            kind: "button".into(),
            disabled: false,
            bounds: None,
        });
        let selection = ModelSelection {
            provider: Some("magpie".into()),
            model: Some("model-a".into()),
            reasoning_effort: Some("max".into()),
        };
        let mut store = ContextStore::default();
        store.append(ContextAppendRequest {
            session_id: "s-prefix".into(),
            role: ContextRole::User,
            content: "hello".into(),
            preset: Some(AgentPreset::Normal),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        });
        let history_one = history(&store, "s-prefix");
        let request_one = build_chat_request(
            "s-prefix",
            AgentPreset::Normal,
            &snapshot_a,
            &history_one,
            &selection,
        );
        let request_other_snapshot = build_chat_request(
            "s-prefix",
            AgentPreset::Normal,
            &snapshot_b,
            &history_one,
            &selection,
        );
        assert_eq!(request_one.messages, request_other_snapshot.messages);
        assert_eq!(request_one.tools, request_other_snapshot.tools);
        assert_eq!(request_one.provider.as_deref(), Some("magpie"));
        assert_eq!(request_one.model.as_deref(), Some("model-a"));
        assert_eq!(
            request_one
                .reasoning
                .as_ref()
                .and_then(|reasoning| reasoning.effort.as_deref()),
            Some("max")
        );
        let system = request_one
            .messages
            .first()
            .unwrap()
            .content
            .clone()
            .unwrap();
        assert!(system.contains("Session: s-prefix"));
        assert!(system.contains("Preset: normal"));
        assert!(!system.contains("UI elements (JSON)"));
        assert!(!system.contains("demo."));
        let tool_names: Vec<&str> = request_one
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        let mut sorted = tool_names.clone();
        sorted.sort_unstable();
        assert_eq!(tool_names, sorted);
        store.append(ContextAppendRequest {
            session_id: "s-prefix".into(),
            role: ContextRole::Assistant,
            content: "done".into(),
            preset: Some(AgentPreset::Normal),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        });
        store.append(ContextAppendRequest {
            session_id: "s-prefix".into(),
            role: ContextRole::User,
            content: "follow up".into(),
            preset: Some(AgentPreset::Normal),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        });
        let history_two = history(&store, "s-prefix");
        let request_two = build_chat_request(
            "s-prefix",
            AgentPreset::Normal,
            &snapshot_b,
            &history_two,
            &selection,
        );
        assert!(request_two.messages.len() > request_one.messages.len());
        assert_eq!(
            &request_two.messages[..request_one.messages.len()],
            &request_one.messages[..]
        );
        assert_eq!(request_two.tools, request_one.tools);
    }
}
