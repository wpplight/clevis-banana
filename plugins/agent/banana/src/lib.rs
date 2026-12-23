#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_contracts::{
    AgentPreset, ContextEntry, ContextHistoryRequest, ContextHistoryResponse, ContextRole,
    PendingToolCall, RunRequest, RunResponse, RunStatus, RuntimeFailure,
    BANANA_SINGLETON_SESSION_ID,
};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use clevis_ui::{
    png_data_uri, svg_data_uri, ActionCallbackRequest, ActionCallbackResponse, PublishRequest,
    RemoveRequest, UiAlign, UiAnchor, UiAnimation, UiChrome, UiContribution, UiEasing, UiImageFit,
    UiNode, UiScrollAxis, UiSlot, UiTextStyle, UiTone, UI_PROTOCOL_VERSION,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const HOME_SURFACE_ID: &str = "banana.home";
const SIDEBAR_SURFACE_ID: &str = "banana.home.sidebar";
const CONTEXT_SURFACE_ID: &str = "banana.home.context";
const AGENT_SURFACE_ID: &str = "banana.agent";
const ALL_SURFACE_IDS: [&str; 4] = [
    SIDEBAR_SURFACE_ID,
    HOME_SURFACE_ID,
    CONTEXT_SURFACE_ID,
    AGENT_SURFACE_ID,
];
const TICK_INTERVAL: Duration = Duration::from_millis(33);
const STATE_POLL_INTERVAL: Duration = Duration::from_millis(150);
const WORKSPACE_REFRESH_INTERVAL: Duration = Duration::from_millis(750);
const MAX_CHAT_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_DISPLAY_MESSAGES: usize = 30;
const MAX_UI_MESSAGES: usize = 30;
const AGENT_OVERLAY_MESSAGES: usize = 6;
const MAX_STORED_MESSAGE_BYTES: usize = 4000;
const MAX_UI_MESSAGE_BYTES: usize = 2000;
const BANANA_SVG: &[u8] = include_bytes!("../../../../assets/banana/banana.svg");
const BANANA_PNG: &[u8] = include_bytes!("../../../../assets/banana/banana-512.png");

fn banana_svg_uri() -> &'static str {
    static URI: OnceLock<String> = OnceLock::new();
    URI.get_or_init(|| svg_data_uri(BANANA_SVG))
}

fn banana_png_uri() -> &'static str {
    static URI: OnceLock<String> = OnceLock::new();
    URI.get_or_init(|| png_data_uri(BANANA_PNG))
}

struct HostBridge(HostContext);

unsafe impl Send for HostBridge {}
unsafe impl Sync for HostBridge {}

impl HostBridge {
    fn invoke(&self, path: &str, method: &str, payload: Vec<u8>) -> Result<Vec<u8>, RpcError> {
        self.0.invoke(path, method, payload)
    }
}

fn call_json<Req: Serialize, Resp: DeserializeOwned>(
    host: &HostBridge,
    path: &str,
    method: &str,
    request: &Req,
) -> Result<Resp, RpcError> {
    let payload =
        serde_json::to_vec(request).map_err(|error| RpcError::new("ENCODE", error.to_string()))?;
    let reply = host.invoke(path, method, payload)?;
    serde_json::from_slice(&reply).map_err(|error| RpcError::new("BAD_RESPONSE", error.to_string()))
}

fn fetch_state_status(host: &HostBridge) -> Result<Value, RpcError> {
    let reply = host.invoke(
        rpc::imports::ui_agent_banana_state::PATH,
        rpc::imports::ui_agent_banana_state::STATUS,
        Vec::new(),
    )?;
    serde_json::from_slice(&reply).map_err(|error| RpcError::new("BAD_RESPONSE", error.to_string()))
}

fn fallback_state_status(error: &RpcError) -> Value {
    json!({
        "plugin": "agent-banana-state",
        "state": "idle",
        "position": {"x": 0.0, "y": 0.0},
        "thought": "",
        "last_error": format!("{}: {}", error.code, error.message),
        "session_id": Value::Null,
        "preset": Value::Null,
    })
}

fn ensure_singleton(host: &HostBridge) -> Result<Value, RpcError> {
    let reply = host.invoke(
        rpc::imports::agent_workspace::PATH,
        rpc::imports::agent_workspace::SINGLETON_REGISTER,
        b"{}".to_vec(),
    )?;
    let value: Value = serde_json::from_slice(&reply)
        .map_err(|error| RpcError::new("BAD_RESPONSE", error.to_string()))?;
    if value.get("session").is_none() {
        return Err(RpcError::new(
            "BAD_RESPONSE",
            "workspace singleton_register response is missing session",
        ));
    }
    Ok(value)
}

fn fetch_history(host: &HostBridge, session_id: &str) -> Result<Vec<ContextEntry>, RpcError> {
    let request = ContextHistoryRequest {
        session_id: session_id.to_string(),
        limit: None,
    };
    let response: ContextHistoryResponse = call_json(
        host,
        rpc::imports::agent_context::PATH,
        rpc::imports::agent_context::HISTORY,
        &request,
    )?;
    Ok(response.entries)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ChatMessageView {
    role: String,
    text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ChatErrorView {
    code: String,
    message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct ChatPendingView {
    id: String,
    name: String,
    #[serde(default)]
    arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Clone, Debug)]
struct ChatState {
    initialized: bool,
    messages: Vec<ChatMessageView>,
    status: String,
    pending_confirmation: Vec<ChatPendingView>,
    error: Option<ChatErrorView>,
    last_answer: Option<String>,
    input_clear_toggle: bool,
    draft: String,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            initialized: false,
            messages: Vec::new(),
            status: "starting".into(),
            pending_confirmation: Vec::new(),
            error: None,
            last_answer: None,
            input_clear_toggle: false,
            draft: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct WorkspaceView {
    id: String,
    name: String,
    dir_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SessionView {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_id: Option<String>,
    #[serde(default)]
    preset: AgentPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct WorkspaceListResponse {
    #[serde(default)]
    workspaces: Vec<WorkspaceView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SessionListResponse {
    #[serde(default)]
    sessions: Vec<SessionView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SessionResponse {
    session: SessionView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SessionCreateRequest {
    workspace_id: String,
    session_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    preset: AgentPreset,
}

struct UiState {
    initialized: bool,
    active_session_id: String,
    agent_expanded: bool,
    chats: HashMap<String, ChatState>,
    workspaces: Vec<WorkspaceView>,
    sessions: Vec<SessionView>,
    workspace_error: Option<String>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            initialized: false,
            active_session_id: String::new(),
            agent_expanded: false,
            chats: HashMap::new(),
            workspaces: Vec::new(),
            sessions: Vec::new(),
            workspace_error: None,
        }
    }
}

enum ChatJob {
    Submit { session_id: String, goal: String },
    Confirm { session_id: String },
    Cancel { session_id: String },
}

struct Shared {
    host: Arc<HostBridge>,
    ui: Mutex<UiState>,
    state_status: Mutex<Option<Value>>,
    jobs: Mutex<Option<Sender<ChatJob>>>,
    published: AtomicBool,
    bridge_error: Mutex<Option<String>>,
    publish: Mutex<PublishState>,
    action_started: AtomicBool,
    stop: Arc<AtomicBool>,
}

#[derive(Default)]
struct PublishState {
    published_contributions: HashMap<String, UiContribution>,
}

impl Shared {
    fn lock_ui(&self) -> std::sync::MutexGuard<'_, UiState> {
        self.ui.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn lock_publish(&self) -> std::sync::MutexGuard<'_, PublishState> {
        self.publish
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn cached_state(&self) -> Option<Value> {
        self.state_status
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn set_cached_state(&self, status: &Value) {
        *self
            .state_status
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(status.clone());
    }

    fn current_state_status(&self) -> Value {
        match fetch_state_status(&self.host) {
            Ok(status) => {
                self.set_cached_state(&status);
                status
            }
            Err(error) => self
                .cached_state()
                .unwrap_or_else(|| fallback_state_status(&error)),
        }
    }

    fn bridge_error_text(&self) -> Option<String> {
        self.bridge_error
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn queue_job(&self, job: ChatJob) -> Result<(), RpcError> {
        let guard = self.jobs.lock().unwrap_or_else(|error| error.into_inner());
        let Some(sender) = guard.as_ref() else {
            return Err(RpcError::new("UNAVAILABLE", "Banana chat executor stopped"));
        };
        sender
            .send(job)
            .map_err(|_| RpcError::new("UNAVAILABLE", "Banana chat executor stopped"))
    }
}

fn truncate_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = 0usize;
    for (index, ch) in text.char_indices() {
        let next = index + ch.len_utf8();
        if next > max_bytes.saturating_sub(3) {
            break;
        }
        end = next;
    }
    let mut truncated = text[..end].to_string();
    truncated.push('…');
    truncated
}

fn derive_messages(entries: &[ContextEntry]) -> Vec<ChatMessageView> {
    let mut messages = Vec::new();
    for entry in entries {
        match entry.role {
            ContextRole::User if !entry.content.trim().is_empty() => {
                messages.push(ChatMessageView {
                    role: "user".into(),
                    text: truncate_bytes(entry.content.trim(), MAX_STORED_MESSAGE_BYTES),
                });
            }
            ContextRole::Assistant
                if !entry.content.trim().is_empty()
                    && entry
                        .tool_calls
                        .as_ref()
                        .map(|calls| calls.is_empty())
                        .unwrap_or(true) =>
            {
                messages.push(ChatMessageView {
                    role: "assistant".into(),
                    text: truncate_bytes(entry.content.trim(), MAX_STORED_MESSAGE_BYTES),
                });
            }
            _ => {}
        }
    }
    let skip = messages.len().saturating_sub(MAX_DISPLAY_MESSAGES);
    messages.into_iter().skip(skip).collect()
}

fn pending_from_entries(entries: &[ContextEntry]) -> Vec<ChatPendingView> {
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
    let completed: std::collections::HashSet<&str> = entries[tail_start..]
        .iter()
        .filter_map(|entry| entry.tool_call_id.as_deref())
        .collect();
    calls
        .iter()
        .filter(|call| !completed.contains(call.id.as_str()))
        .map(|call| ChatPendingView {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            reason: None,
        })
        .collect()
}

fn pending_views(calls: Vec<PendingToolCall>) -> Vec<ChatPendingView> {
    calls
        .into_iter()
        .map(|call| ChatPendingView {
            id: call.id,
            name: call.name,
            arguments: call.arguments,
            reason: call.reason,
        })
        .collect()
}

fn error_view(failure: RuntimeFailure) -> ChatErrorView {
    ChatErrorView {
        code: failure.code,
        message: failure.message,
        tool: failure.tool,
    }
}

fn run_status_str(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Completed => "completed",
        RunStatus::AwaitingConfirmation => "awaiting_confirmation",
        RunStatus::Denied => "denied",
        RunStatus::Error => "error",
        RunStatus::MaxSteps => "max_steps",
        RunStatus::Timeout => "timeout",
        RunStatus::Cancelled => "cancelled",
    }
}

fn preset_for_session(session_id: &str) -> AgentPreset {
    if session_id == BANANA_SINGLETON_SESSION_ID {
        AgentPreset::Banana
    } else {
        AgentPreset::Normal
    }
}

fn session_info(ui: &UiState, session_id: &str) -> (Option<String>, Option<String>, AgentPreset) {
    if session_id == BANANA_SINGLETON_SESSION_ID {
        return (None, None, AgentPreset::Banana);
    }
    if let Some(session) = ui.sessions.iter().find(|session| session.id == session_id) {
        return (
            session.workspace_id.clone(),
            session.name.clone(),
            AgentPreset::Normal,
        );
    }
    (None, None, AgentPreset::Normal)
}

fn session_display_name(ui: &UiState, session_id: &str) -> String {
    if let Some(session) = ui.sessions.iter().find(|session| session.id == session_id) {
        if let Some(name) = &session.name {
            if !name.trim().is_empty() {
                return truncate_bytes(name, 80);
            }
        }
    }
    if session_id.is_empty() {
        "No project session".into()
    } else {
        truncate_bytes(session_id, 80)
    }
}

fn workspace_name(ui: &UiState, workspace_id: Option<&str>) -> Option<String> {
    let id = workspace_id?;
    ui.workspaces
        .iter()
        .find(|workspace| workspace.id == id)
        .map(|workspace| truncate_bytes(&workspace.name, 80))
}

fn chat_status_json(session_id: &str, chat: &ChatState) -> Value {
    json!({
        "session_id": session_id,
        "preset": preset_for_session(session_id).as_str(),
        "status": chat.status,
        "messages": chat.messages,
        "pending_confirmation": chat.pending_confirmation,
        "error": chat.error,
        "last_answer": chat.last_answer,
        "initialized": chat.initialized,
        "history_source": "/agent/context",
    })
}

fn fetch_workspaces_and_sessions(
    host: &HostBridge,
) -> Result<(Vec<WorkspaceView>, Vec<SessionView>), RpcError> {
    let workspaces: WorkspaceListResponse = call_json(
        host,
        rpc::imports::agent_workspace::PATH,
        rpc::imports::agent_workspace::WORKSPACE_LIST,
        &json!({}),
    )?;
    let sessions: SessionListResponse = call_json(
        host,
        rpc::imports::agent_workspace::PATH,
        rpc::imports::agent_workspace::SESSION_LIST,
        &json!({}),
    )?;
    Ok((workspaces.workspaces, sessions.sessions))
}

fn refresh_workspaces(shared: &Shared) {
    match fetch_workspaces_and_sessions(&shared.host) {
        Ok((workspaces, sessions)) => {
            let mut ui = shared.lock_ui();
            ui.workspaces = workspaces;
            ui.sessions = sessions;
            ui.workspace_error = None;
        }
        Err(error) => {
            let mut ui = shared.lock_ui();
            ui.workspace_error = Some(format!("{}: {}", error.code, error.message));
        }
    }
}

fn ensure_chat_initialized(shared: &Shared, session_id: &str) -> Result<(), RpcError> {
    {
        let ui = shared.lock_ui();
        if ui
            .chats
            .get(session_id)
            .map(|chat| chat.initialized)
            .unwrap_or(false)
        {
            return Ok(());
        }
    }
    let entries = fetch_history(&shared.host, session_id)?;
    let mut ui = shared.lock_ui();
    let chat = ui.chats.entry(session_id.to_string()).or_default();
    if chat.initialized {
        return Ok(());
    }
    chat.messages = derive_messages(&entries);
    chat.pending_confirmation = pending_from_entries(&entries);
    chat.status = if chat.pending_confirmation.is_empty() {
        "ready".into()
    } else {
        "awaiting_confirmation".into()
    };
    chat.error = chat
        .pending_confirmation
        .first()
        .map(|pending| ChatErrorView {
            code: "CONFIRMATION_REQUIRED".into(),
            message: "pending tool calls require confirmation".into(),
            tool: Some(pending.name.clone()),
        });
    chat.last_answer = chat
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "assistant")
        .map(|message| message.text.clone());
    chat.initialized = true;
    Ok(())
}

fn ensure_active_normal_session(shared: &Shared) {
    let candidate = {
        let ui = shared.lock_ui();
        let valid = !ui.active_session_id.is_empty()
            && ui.sessions.iter().any(|session| {
                session.id == ui.active_session_id && session.preset == AgentPreset::Normal
            });
        if valid {
            None
        } else {
            let mut sessions: Vec<&SessionView> = ui
                .sessions
                .iter()
                .filter(|session| {
                    session.id != BANANA_SINGLETON_SESSION_ID
                        && session.preset == AgentPreset::Normal
                })
                .collect();
            sessions.sort_by(|left, right| left.id.cmp(&right.id));
            sessions.first().map(|session| session.id.clone())
        }
    };
    if let Some(session_id) = candidate {
        if ensure_chat_initialized(shared, &session_id).is_ok() {
            shared.lock_ui().active_session_id = session_id;
        }
    }
}

fn record_init_error(shared: &Shared, error: &RpcError) {
    let mut ui = shared.lock_ui();
    let chat = ui
        .chats
        .entry(BANANA_SINGLETON_SESSION_ID.to_string())
        .or_default();
    if chat.initialized || chat.status == "running" {
        return;
    }
    chat.status = "error".into();
    chat.error = Some(ChatErrorView {
        code: error.code.clone(),
        message: error.message.clone(),
        tool: None,
    });
}

fn initialize_ui(shared: &Shared) -> Result<(), RpcError> {
    ensure_singleton(&shared.host)?;
    refresh_workspaces(shared);
    ensure_chat_initialized(shared, BANANA_SINGLETON_SESSION_ID)?;
    ensure_active_normal_session(shared);
    Ok(())
}

fn process_chat_job(shared: &Shared, job: ChatJob) {
    let (session_id, request) = match job {
        ChatJob::Submit { session_id, goal } => {
            let preset = preset_for_session(&session_id);
            (
                session_id.clone(),
                RunRequest {
                    session_id,
                    goal,
                    confirmed: false,
                    preset,
                    max_steps: None,
                    timeout_ms: None,
                    resume: false,
                    cancel_pending: false,
                },
            )
        }
        ChatJob::Confirm { session_id } => {
            let preset = preset_for_session(&session_id);
            (
                session_id.clone(),
                RunRequest {
                    session_id,
                    goal: String::new(),
                    confirmed: true,
                    preset,
                    max_steps: None,
                    timeout_ms: None,
                    resume: true,
                    cancel_pending: false,
                },
            )
        }
        ChatJob::Cancel { session_id } => {
            let preset = preset_for_session(&session_id);
            (
                session_id.clone(),
                RunRequest {
                    session_id,
                    goal: String::new(),
                    confirmed: false,
                    preset,
                    max_steps: None,
                    timeout_ms: None,
                    resume: true,
                    cancel_pending: true,
                },
            )
        }
    };

    let mut setup_error: Option<RpcError> = None;
    if session_id == BANANA_SINGLETON_SESSION_ID {
        if let Err(error) = ensure_singleton(&shared.host) {
            setup_error = Some(error);
        }
    }

    let result: Result<RunResponse, RpcError> = match setup_error {
        Some(error) => Err(error),
        None => call_json(
            &shared.host,
            rpc::imports::agent_runtime::PATH,
            rpc::imports::agent_runtime::RUN,
            &request,
        ),
    };

    let history_result = fetch_history(&shared.host, &session_id);
    let mut ui = shared.lock_ui();
    let chat = ui.chats.entry(session_id).or_default();
    match result {
        Ok(response) => {
            let status = run_status_str(response.status).to_string();
            let mut pending = response.pending_confirmation.map(pending_views);
            let mut last_answer = response.answer.clone();
            match history_result {
                Ok(entries) => {
                    chat.messages = derive_messages(&entries);
                    if pending.is_none() {
                        pending = Some(pending_from_entries(&entries));
                    }
                    if last_answer.is_none() {
                        last_answer = chat
                            .messages
                            .iter()
                            .rev()
                            .find(|message| message.role == "assistant")
                            .map(|message| message.text.clone());
                    }
                    chat.initialized = true;
                }
                Err(error) => {
                    if pending.is_none() {
                        pending = Some(chat.pending_confirmation.clone());
                    }
                    if chat.error.is_none() {
                        chat.error = Some(ChatErrorView {
                            code: error.code,
                            message: error.message,
                            tool: None,
                        });
                    }
                }
            }
            chat.status = status;
            chat.error = response.error.map(error_view);
            chat.pending_confirmation = pending.unwrap_or_default();
            if let Some(answer) = last_answer {
                chat.last_answer = Some(answer);
            } else if chat.messages.is_empty() {
                chat.last_answer = None;
            }
        }
        Err(error) => {
            chat.status = "error".into();
            chat.error = Some(ChatErrorView {
                code: error.code,
                message: error.message,
                tool: None,
            });
            if let Ok(entries) = history_result {
                chat.messages = derive_messages(&entries);
                chat.pending_confirmation = pending_from_entries(&entries);
                chat.initialized = true;
                chat.last_answer = chat
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == "assistant")
                    .map(|message| message.text.clone());
            }
        }
    }
}

fn run_executor(shared: Arc<Shared>, receiver: Receiver<ChatJob>) {
    while let Ok(job) = receiver.recv() {
        process_chat_job(&shared, job);
    }
}

fn publish_surface(
    host: &HostBridge,
    instance_token: &str,
    contribution: &UiContribution,
) -> Result<(), RpcError> {
    let request = PublishRequest {
        contribution: contribution.clone(),
        instance_token: Some(instance_token.to_string()),
    };
    let payload =
        serde_json::to_vec(&request).map_err(|error| RpcError::new("ENCODE", error.to_string()))?;
    host.invoke(
        rpc::imports::ui_bridge::PATH,
        rpc::imports::ui_bridge::PUBLISH,
        payload,
    )?;
    Ok(())
}

fn remove_surface(
    host: &HostBridge,
    instance_token: &str,
    surface_id: &str,
) -> Result<(), RpcError> {
    let request = RemoveRequest {
        surface_id: surface_id.into(),
        instance_token: Some(instance_token.to_string()),
    };
    let payload =
        serde_json::to_vec(&request).map_err(|error| RpcError::new("ENCODE", error.to_string()))?;
    host.invoke(
        rpc::imports::ui_bridge::PATH,
        rpc::imports::ui_bridge::REMOVE,
        payload,
    )?;
    Ok(())
}

fn set_bridge_error(shared: &Shared, error: Option<String>) {
    *shared
        .bridge_error
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = error;
}

fn tone_for_banana_state(state: &str) -> UiTone {
    match state {
        "thinking" | "acting" => UiTone::Info,
        "flying" => UiTone::Warning,
        "idle" => UiTone::Success,
        _ => UiTone::Neutral,
    }
}

fn tone_for_chat_status(status: &str) -> UiTone {
    match status {
        "completed" => UiTone::Success,
        "running" | "ready" => UiTone::Info,
        "awaiting_confirmation" => UiTone::Warning,
        "denied" | "error" | "cancelled" | "timeout" | "max_steps" => UiTone::Danger,
        _ => UiTone::Neutral,
    }
}

fn display_status(status: &str) -> &'static str {
    match status {
        "starting" => "Starting",
        "ready" => "Ready",
        "running" => "Working…",
        "completed" => "Completed",
        "awaiting_confirmation" => "Needs approval",
        "denied" => "Denied",
        "error" => "Error",
        "cancelled" => "Stopped",
        "timeout" => "Timed out",
        "max_steps" => "Step limit",
        _ => "Idle",
    }
}

fn pending_summary(pending: &[ChatPendingView]) -> String {
    pending
        .iter()
        .map(|call| {
            let target = call
                .arguments
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("");
            if target.is_empty() {
                call.name.clone()
            } else {
                format!("{} {}", call.name, target)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn string_field(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(Value::as_str).map(str::to_string)
}

fn state_kind(state_status: &Value) -> String {
    let state = string_field(state_status, "state").unwrap_or_else(|| "idle".into());
    state
        .split(|ch: char| ch.is_whitespace() || ch == '{')
        .next()
        .unwrap_or("idle")
        .to_ascii_lowercase()
}

fn home_contribution(
    surface_id: &str,
    title: &str,
    slot: UiSlot,
    order: i32,
    root: UiNode,
) -> UiContribution {
    UiContribution {
        protocol: UI_PROTOCOL_VERSION,
        surface_id: surface_id.into(),
        title: Some(title.into()),
        window: "home".into(),
        category: None,
        chrome: Some(UiChrome::Plain),
        slot,
        order,
        root,
    }
}

fn bubble(id: &str, text: &str, role: &str, max_width: u16) -> UiNode {
    let is_user = role == "user";
    UiNode::Panel {
        id: id.into(),
        title: None,
        tone: if is_user { None } else { Some(UiTone::Info) },
        grow: false,
        padding: Some(8),
        max_width: Some(max_width),
        align: Some(if is_user {
            UiAlign::End
        } else {
            UiAlign::Start
        }),
        elevated: false,
        children: vec![UiNode::Text {
            id: format!("{id}.text"),
            text: truncate_bytes(text, MAX_UI_MESSAGE_BYTES),
            style: UiTextStyle::Body,
        }],
    }
}

fn message_bubbles(
    messages: &[ChatMessageView],
    prefix: &str,
    limit: usize,
    max_width: u16,
) -> Vec<UiNode> {
    let skip = messages.len().saturating_sub(limit);
    messages
        .iter()
        .skip(skip)
        .enumerate()
        .map(|(index, message)| {
            bubble(
                &format!("{prefix}.{}", index + 1),
                &message.text,
                &message.role,
                max_width,
            )
        })
        .collect()
}

fn build_sidebar_contribution(ui: &UiState, bridge_error: Option<&str>) -> UiContribution {
    let mut children = Vec::new();
    children.push(UiNode::Row {
        id: "banana.sidebar.header".into(),
        gap: Some(2),
        children: vec![
            UiNode::Image {
                id: "banana.sidebar.avatar".into(),
                src: banana_png_uri().into(),
                alt: Some("Super Banana agent".into()),
                fit: UiImageFit::Contain,
                width: Some(40),
                height: Some(40),
                action: Some("session.banana".into()),
                payload: Some(json!({"session_id": BANANA_SINGLETON_SESSION_ID})),
            },
            UiNode::Column {
                id: "banana.sidebar.header_text".into(),
                gap: Some(0),
                children: vec![
                    UiNode::Text {
                        id: "banana.sidebar.title".into(),
                        text: "Super Banana".into(),
                        style: UiTextStyle::Heading,
                    },
                    UiNode::Text {
                        id: "banana.sidebar.subtitle".into(),
                        text: "Super agent for Clevis".into(),
                        style: UiTextStyle::Muted,
                    },
                ],
            },
        ],
    });
    let banana_status = ui
        .chats
        .get(BANANA_SINGLETON_SESSION_ID)
        .map(|chat| chat.status.clone())
        .unwrap_or_else(|| "ready".into());
    children.push(UiNode::ListItem {
        id: "banana.sidebar.banana".into(),
        title: "Floating chat".into(),
        subtitle: Some("Super Banana · full Clevis control".into()),
        badge: Some(truncate_bytes(display_status(&banana_status), 24)),
        badge_tone: tone_for_chat_status(&banana_status),
        icon: None,
        action: "session.banana".into(),
        payload: Some(json!({"session_id": BANANA_SINGLETON_SESSION_ID})),
        selected: ui.agent_expanded,
        disabled: false,
        depth: None,
    });
    children.push(UiNode::Divider {
        id: "banana.sidebar.divider.top".into(),
    });
    children.push(UiNode::Row {
        id: "banana.sidebar.projects.header".into(),
        gap: Some(2),
        children: vec![
            UiNode::Text {
                id: "banana.sidebar.projects_label".into(),
                text: "PROJECTS".into(),
                style: UiTextStyle::Label,
            },
            UiNode::Spacer {
                id: "banana.sidebar.projects.spacer".into(),
                size: None,
                grow: true,
            },
            UiNode::Text {
                id: "banana.sidebar.projects.count".into(),
                text: format!(
                    "{}",
                    ui.sessions
                        .iter()
                        .filter(|s| s.preset == AgentPreset::Normal)
                        .count()
                ),
                style: UiTextStyle::Small,
            },
        ],
    });
    if ui.workspaces.is_empty() {
        children.push(UiNode::Text {
            id: "banana.sidebar.workspaces_empty".into(),
            text: "No project workspaces yet.".into(),
            style: UiTextStyle::Small,
        });
    } else {
        for (workspace_index, workspace) in ui.workspaces.iter().enumerate() {
            children.push(UiNode::Row {
                id: format!("banana.sidebar.ws.{}.header", workspace_index),
                gap: Some(2),
                children: vec![
                    UiNode::Text {
                        id: format!("banana.sidebar.ws.{}.name", workspace_index),
                        text: truncate_bytes(&workspace.name, 80),
                        style: UiTextStyle::Strong,
                    },
                    UiNode::Spacer {
                        id: format!("banana.sidebar.ws.{}.spacer", workspace_index),
                        size: None,
                        grow: true,
                    },
                    UiNode::Button {
                        id: format!("banana.sidebar.ws.{}.new", workspace_index),
                        label: "New chat".into(),
                        action: "session.new".into(),
                        payload: Some(json!({"workspace_id": workspace.id})),
                        tone: UiTone::Neutral,
                        selected: false,
                        disabled: false,
                        compact: true,
                    },
                ],
            });
            children.push(UiNode::Text {
                id: format!("banana.sidebar.ws.{}.path", workspace_index),
                text: truncate_bytes(&workspace.dir_path, 120),
                style: UiTextStyle::Small,
            });
            let sessions: Vec<&SessionView> = ui
                .sessions
                .iter()
                .filter(|session| session.workspace_id.as_deref() == Some(workspace.id.as_str()))
                .collect();
            if sessions.is_empty() {
                children.push(UiNode::Text {
                    id: format!("banana.sidebar.ws.{}.empty", workspace_index),
                    text: "No sessions yet · start a new chat".into(),
                    style: UiTextStyle::Small,
                });
            }
            for (session_index, session) in sessions.iter().enumerate() {
                let selected = ui.active_session_id == session.id;
                let title = session
                    .name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| session.id.clone());
                let status = ui
                    .chats
                    .get(&session.id)
                    .map(|chat| chat.status.clone())
                    .unwrap_or_else(|| "ready".into());
                children.push(UiNode::ListItem {
                    id: format!(
                        "banana.sidebar.ws.{}.session.{}",
                        workspace_index, session_index
                    ),
                    title: truncate_bytes(&title, 80),
                    subtitle: Some(truncate_bytes(&session.id, 140)),
                    badge: Some(truncate_bytes(display_status(&status), 24)),
                    badge_tone: if selected {
                        tone_for_chat_status(&status)
                    } else {
                        UiTone::Neutral
                    },
                    icon: None,
                    action: "session.select".into(),
                    payload: Some(json!({"session_id": session.id})),
                    selected,
                    disabled: false,
                    depth: None,
                });
            }
        }
    }
    if let Some(error) = &ui.workspace_error {
        children.push(UiNode::Text {
            id: "banana.sidebar.workspace_error".into(),
            text: format!("Workspace error: {}", truncate_bytes(error, 500)),
            style: UiTextStyle::Small,
        });
    }
    if let Some(error) = bridge_error {
        children.push(UiNode::Text {
            id: "banana.sidebar.bridge_error".into(),
            text: format!("Bridge error: {}", truncate_bytes(error, 500)),
            style: UiTextStyle::Small,
        });
    }
    children.push(UiNode::Spacer {
        id: "banana.sidebar.spacer".into(),
        size: None,
        grow: true,
    });
    children.push(UiNode::Text {
        id: "banana.sidebar.footer".into(),
        text: "Drag the banana to move it. Click to chat; Esc closes.".into(),
        style: UiTextStyle::Small,
    });
    let root = UiNode::Panel {
        id: "banana.sidebar.root".into(),
        title: None,
        tone: None,
        grow: true,
        padding: Some(12),
        max_width: None,
        align: None,
        elevated: false,
        children: vec![UiNode::Column {
            id: "banana.sidebar.body".into(),
            gap: Some(2),
            children,
        }],
    };
    home_contribution(
        SIDEBAR_SURFACE_ID,
        "Banana Workspace",
        UiSlot::Left,
        10,
        root,
    )
}

fn build_chat_contribution(ui: &UiState, bridge_error: Option<&str>) -> UiContribution {
    let active = ui.active_session_id.clone();
    let has_active = !active.is_empty();
    let (workspace_id, _session_name, _preset) = session_info(ui, &active);
    let chat = ui
        .chats
        .get(&active)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let title = session_display_name(ui, &active);
    let workspace_label =
        workspace_name(ui, workspace_id.as_deref()).unwrap_or_else(|| "Project workspace".into());

    let mut children = Vec::new();
    if has_active {
        let mut header = vec![
            UiNode::Column {
                id: "banana.chat.title_col".into(),
                gap: Some(0),
                children: vec![
                    UiNode::Text {
                        id: "banana.chat.title".into(),
                        text: title,
                        style: UiTextStyle::Heading,
                    },
                    UiNode::Text {
                        id: "banana.chat.subtitle".into(),
                        text: format!("{} · normal session", workspace_label),
                        style: UiTextStyle::Muted,
                    },
                ],
            },
            UiNode::Spacer {
                id: "banana.chat.header.spacer".into(),
                size: None,
                grow: true,
            },
            UiNode::Badge {
                id: "banana.chat.preset".into(),
                text: "normal".into(),
                tone: UiTone::Neutral,
            },
            UiNode::Badge {
                id: "banana.chat.status".into(),
                text: truncate_bytes(display_status(&chat.status), 60),
                tone: tone_for_chat_status(&chat.status),
            },
        ];
        if let Some(workspace_id) = &workspace_id {
            header.push(UiNode::Button {
                id: "banana.chat.new_session".into(),
                label: "New chat".into(),
                action: "session.new".into(),
                payload: Some(json!({"workspace_id": workspace_id})),
                tone: UiTone::Neutral,
                selected: false,
                disabled: false,
                compact: true,
            });
        }
        children.push(UiNode::Row {
            id: "banana.chat.header".into(),
            gap: Some(2),
            children: header,
        });
        children.push(UiNode::Divider {
            id: "banana.chat.divider.top".into(),
        });
        children.push(UiNode::Row {
            id: "banana.chat.scope_row".into(),
            gap: Some(2),
            children: vec![
                UiNode::Text {
                    id: "banana.chat.scope".into(),
                    text: "Project session · UI tools only".into(),
                    style: UiTextStyle::Small,
                },
                UiNode::Spacer {
                    id: "banana.chat.scope.spacer".into(),
                    size: None,
                    grow: true,
                },
                UiNode::Text {
                    id: "banana.chat.history_hint".into(),
                    text: format!("{} messages", chat.messages.len()),
                    style: UiTextStyle::Small,
                },
            ],
        });
        if let Some(error) = &chat.error {
            children.push(UiNode::Panel {
                id: "banana.chat.error_panel".into(),
                title: None,
                tone: Some(UiTone::Danger),
                grow: false,
                padding: Some(8),
                max_width: None,
                align: None,
                elevated: false,
                children: vec![UiNode::Text {
                    id: "banana.chat.error".into(),
                    text: format!("{}: {}", error.code, truncate_bytes(&error.message, 1800)),
                    style: UiTextStyle::Small,
                }],
            });
        }
        if !chat.pending_confirmation.is_empty() && chat.status == "awaiting_confirmation" {
            children.push(UiNode::Panel {
                id: "banana.chat.pending_panel".into(),
                title: None,
                tone: Some(UiTone::Warning),
                grow: false,
                padding: Some(8),
                max_width: None,
                align: None,
                elevated: false,
                children: vec![UiNode::Row {
                    id: "banana.chat.pending_row".into(),
                    gap: Some(2),
                    children: vec![
                        UiNode::Text {
                            id: "banana.chat.pending".into(),
                            text: format!(
                                "Approval needed: {}",
                                truncate_bytes(&pending_summary(&chat.pending_confirmation), 900)
                            ),
                            style: UiTextStyle::Small,
                        },
                        UiNode::Spacer {
                            id: "banana.chat.pending.spacer".into(),
                            size: None,
                            grow: true,
                        },
                        UiNode::Button {
                            id: "banana.chat.confirm".into(),
                            label: "Confirm".into(),
                            action: "chat.confirm".into(),
                            payload: None,
                            tone: UiTone::Warning,
                            selected: false,
                            disabled: false,
                            compact: true,
                        },
                        UiNode::Button {
                            id: "banana.chat.cancel".into(),
                            label: "Cancel".into(),
                            action: "chat.cancel".into(),
                            payload: None,
                            tone: UiTone::Neutral,
                            selected: false,
                            disabled: false,
                            compact: true,
                        },
                    ],
                }],
            });
        }
        let mut message_nodes =
            message_bubbles(&chat.messages, "banana.chat.message", MAX_UI_MESSAGES, 520);
        if message_nodes.is_empty() {
            message_nodes.push(UiNode::Text {
                id: "banana.chat.empty".into(),
                text: "Start a conversation in this project session.".into(),
                style: UiTextStyle::Muted,
            });
        }
        children.push(UiNode::Scroll {
            id: "banana.messages".into(),
            axis: UiScrollAxis::Vertical,
            grow: true,
            children: vec![UiNode::Column {
                id: "banana.messages.col".into(),
                gap: Some(2),
                children: message_nodes,
            }],
        });
        children.push(UiNode::Panel {
            id: "banana.composer".into(),
            title: None,
            tone: None,
            grow: false,
            padding: Some(10),
            max_width: None,
            align: None,
            elevated: false,
            children: vec![
                UiNode::TextInput {
                    id: "banana.input".into(),
                    label: None,
                    placeholder: Some("Ask for a follow-up change…".into()),
                    value: if chat.input_clear_toggle {
                        Some(String::new())
                    } else {
                        None
                    },
                    action: "chat.send".into(),
                    change_action: Some("chat.draft".into()),
                    payload: None,
                    disabled: false,
                    autofocus: true,
                    escape_action: None,
                },
                UiNode::Row {
                    id: "banana.composer.row".into(),
                    gap: Some(2),
                    children: vec![
                        UiNode::Badge {
                            id: "banana.composer.mode".into(),
                            text: "normal".into(),
                            tone: UiTone::Neutral,
                        },
                        UiNode::Spacer {
                            id: "banana.composer.spacer".into(),
                            size: None,
                            grow: true,
                        },
                        UiNode::Button {
                            id: "banana.send".into(),
                            label: "Send".into(),
                            action: "chat.send".into(),
                            payload: Some(json!({"submit": "button"})),
                            tone: UiTone::Info,
                            selected: false,
                            disabled: false,
                            compact: false,
                        },
                    ],
                },
            ],
        });
    } else {
        children.push(UiNode::Row {
            id: "banana.chat.header".into(),
            gap: Some(2),
            children: vec![
                UiNode::Text {
                    id: "banana.chat.title".into(),
                    text: "Project sessions".into(),
                    style: UiTextStyle::Heading,
                },
                UiNode::Spacer {
                    id: "banana.chat.header.spacer".into(),
                    size: None,
                    grow: true,
                },
                UiNode::Badge {
                    id: "banana.chat.status".into(),
                    text: "no session".into(),
                    tone: UiTone::Neutral,
                },
            ],
        });
        children.push(UiNode::Divider {
            id: "banana.chat.divider.top".into(),
        });
        children.push(UiNode::Panel {
            id: "banana.chat.no_session".into(),
            title: None,
            tone: Some(UiTone::Info),
            grow: false,
            padding: Some(16),
            max_width: Some(520),
            align: Some(UiAlign::Center),
            elevated: false,
            children: vec![
                UiNode::Text {
                    id: "banana.chat.empty".into(),
                    text: "No project session selected".into(),
                    style: UiTextStyle::Strong,
                },
                UiNode::Text {
                    id: "banana.chat.no_session_hint".into(),
                    text: "Choose a project session in the sidebar or create a new chat. Super Banana is available from the floating banana at any time."
                        .into(),
                    style: UiTextStyle::Muted,
                },
            ],
        });
        children.push(UiNode::Spacer {
            id: "banana.chat.empty_spacer".into(),
            size: None,
            grow: true,
        });
    }
    if let Some(error) = bridge_error {
        children.push(UiNode::Text {
            id: "banana.bridge_error".into(),
            text: format!("Bridge error: {}", truncate_bytes(error, 500)),
            style: UiTextStyle::Small,
        });
    }
    let root = UiNode::Panel {
        id: "banana.home.root".into(),
        title: None,
        tone: None,
        grow: true,
        padding: Some(16),
        max_width: None,
        align: None,
        elevated: false,
        children: vec![UiNode::Column {
            id: "banana.body".into(),
            gap: Some(2),
            children,
        }],
    };
    home_contribution(HOME_SURFACE_ID, "Banana Chat", UiSlot::Center, 10, root)
}

fn build_context_contribution(
    ui: &UiState,
    state_status: &Value,
    bridge_error: Option<&str>,
) -> UiContribution {
    let active = ui.active_session_id.clone();
    let has_active = !active.is_empty();
    let (workspace_id, _session_name, _preset) = session_info(ui, &active);
    let chat = ui
        .chats
        .get(&active)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let banana_chat = ui
        .chats
        .get(BANANA_SINGLETON_SESSION_ID)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let state = state_kind(state_status);
    let thought = string_field(state_status, "thought").unwrap_or_default();
    let workspace_label = workspace_name(ui, workspace_id.as_deref())
        .or_else(|| workspace_id.clone())
        .unwrap_or_else(|| "—".into());

    let mut children = vec![UiNode::Row {
        id: "banana.context.header".into(),
        gap: Some(2),
        children: vec![
            UiNode::Text {
                id: "banana.context.title".into(),
                text: "Context".into(),
                style: UiTextStyle::Heading,
            },
            UiNode::Spacer {
                id: "banana.context.header.spacer".into(),
                size: None,
                grow: true,
            },
            UiNode::Badge {
                id: "banana.context.agent_state".into(),
                text: truncate_bytes(&state, 40),
                tone: tone_for_banana_state(&state),
            },
        ],
    }];
    children.push(UiNode::Divider {
        id: "banana.context.divider.top".into(),
    });
    if has_active {
        let mut session_children = vec![
            UiNode::Text {
                id: "banana.context.session.label".into(),
                text: "CURRENT SESSION".into(),
                style: UiTextStyle::Label,
            },
            UiNode::Text {
                id: "banana.context.session".into(),
                text: session_display_name(ui, &active),
                style: UiTextStyle::Strong,
            },
            UiNode::Text {
                id: "banana.context.session_id".into(),
                text: truncate_bytes(&active, 120),
                style: UiTextStyle::Small,
            },
            UiNode::Text {
                id: "banana.context.workspace".into(),
                text: format!("Workspace · {}", workspace_label),
                style: UiTextStyle::Small,
            },
            UiNode::Row {
                id: "banana.context.session.badges".into(),
                gap: Some(1),
                children: vec![
                    UiNode::Badge {
                        id: "banana.context.preset".into(),
                        text: "normal".into(),
                        tone: UiTone::Neutral,
                    },
                    UiNode::Badge {
                        id: "banana.context.status".into(),
                        text: truncate_bytes(display_status(&chat.status), 40),
                        tone: tone_for_chat_status(&chat.status),
                    },
                ],
            },
        ];
        session_children.push(UiNode::Text {
            id: "banana.context.tools_label".into(),
            text: "CAPABILITIES".into(),
            style: UiTextStyle::Label,
        });
        session_children.push(UiNode::Badge {
            id: "banana.context.tools".into(),
            text: "UI tools only".into(),
            tone: UiTone::Neutral,
        });
        session_children.push(UiNode::Text {
            id: "banana.context.tools_scope".into(),
            text: "list, click, type, scroll, drag, screenshot. Gateway tools (clevis.*) are exclusive to Super Banana."
                .into(),
            style: UiTextStyle::Small,
        });
        session_children.push(UiNode::Text {
            id: "banana.context.history_label".into(),
            text: "HISTORY".into(),
            style: UiTextStyle::Label,
        });
        session_children.push(UiNode::Text {
            id: "banana.context.history".into(),
            text: format!("/agent/context · {} messages", chat.messages.len()),
            style: UiTextStyle::Small,
        });
        session_children.push(UiNode::Text {
            id: "banana.context.thought".into(),
            text: if thought.trim().is_empty() {
                "No active thought".into()
            } else {
                truncate_bytes(&thought, 300)
            },
            style: UiTextStyle::Small,
        });
        children.push(UiNode::Panel {
            id: "banana.context.session.panel".into(),
            title: None,
            tone: None,
            grow: false,
            padding: Some(12),
            max_width: None,
            align: None,
            elevated: false,
            children: vec![UiNode::Column {
                id: "banana.context.session.panel.body".into(),
                gap: Some(1),
                children: session_children,
            }],
        });
        if !chat.pending_confirmation.is_empty() {
            children.push(UiNode::Panel {
                id: "banana.context.pending_panel".into(),
                title: None,
                tone: Some(UiTone::Warning),
                grow: false,
                padding: Some(10),
                max_width: None,
                align: None,
                elevated: false,
                children: vec![UiNode::Text {
                    id: "banana.context.pending".into(),
                    text: format!(
                        "Approval needed: {}",
                        truncate_bytes(&pending_summary(&chat.pending_confirmation), 500)
                    ),
                    style: UiTextStyle::Small,
                }],
            });
        }
        if let Some(error) = &chat.error {
            children.push(UiNode::Panel {
                id: "banana.context.error_panel".into(),
                title: None,
                tone: Some(UiTone::Danger),
                grow: false,
                padding: Some(10),
                max_width: None,
                align: None,
                elevated: false,
                children: vec![UiNode::Text {
                    id: "banana.context.error".into(),
                    text: format!("{}: {}", error.code, truncate_bytes(&error.message, 500)),
                    style: UiTextStyle::Small,
                }],
            });
        }
    } else {
        children.push(UiNode::Text {
            id: "banana.context.no_session".into(),
            text: "Select or create a project session to see its context here.".into(),
            style: UiTextStyle::Muted,
        });
    }
    children.push(UiNode::Divider {
        id: "banana.context.divider.agent".into(),
    });
    children.push(UiNode::Panel {
        id: "banana.context.banana.panel".into(),
        title: None,
        tone: Some(UiTone::Info),
        grow: false,
        padding: Some(12),
        max_width: None,
        align: None,
        elevated: false,
        children: vec![UiNode::Column {
            id: "banana.context.banana.body".into(),
            gap: Some(1),
            children: vec![
                UiNode::Row {
                    id: "banana.context.banana.header".into(),
                    gap: Some(2),
                    children: vec![
                        UiNode::Text {
                            id: "banana.context.banana.title".into(),
                            text: "SUPER BANANA".into(),
                            style: UiTextStyle::Label,
                        },
                        UiNode::Spacer {
                            id: "banana.context.banana.spacer".into(),
                            size: None,
                            grow: true,
                        },
                        UiNode::Badge {
                            id: "banana.context.banana.status".into(),
                            text: truncate_bytes(display_status(&banana_chat.status), 40),
                            tone: tone_for_chat_status(&banana_chat.status),
                        },
                    ],
                },
                UiNode::Text {
                    id: "banana.context.banana.hint".into(),
                    text: "Floating super agent in this window. Drag the banana anywhere; click it to chat."
                        .into(),
                    style: UiTextStyle::Small,
                },
                UiNode::Row {
                    id: "banana.context.banana.actions".into(),
                    gap: Some(1),
                    children: vec![UiNode::Button {
                        id: "banana.context.banana.open".into(),
                        label: if ui.agent_expanded {
                            "Close chat".into()
                        } else {
                            "Open chat".into()
                        },
                        action: if ui.agent_expanded {
                            "agent.collapse".into()
                        } else {
                            "agent.open".into()
                        },
                        payload: Some(json!({"session_id": BANANA_SINGLETON_SESSION_ID})),
                        tone: UiTone::Info,
                        selected: false,
                        disabled: false,
                        compact: true,
                    }],
                },
            ],
        }],
    });
    if let Some(error) = state_status
        .get("last_error")
        .and_then(Value::as_str)
        .filter(|error| !error.trim().is_empty())
    {
        children.push(UiNode::Text {
            id: "banana.context.state_error".into(),
            text: format!("Runtime event error: {}", truncate_bytes(error, 400)),
            style: UiTextStyle::Small,
        });
    }
    if let Some(error) = bridge_error {
        children.push(UiNode::Text {
            id: "banana.context.bridge_error".into(),
            text: format!("Bridge error: {}", truncate_bytes(error, 400)),
            style: UiTextStyle::Small,
        });
    }
    children.push(UiNode::Spacer {
        id: "banana.context.spacer".into(),
        size: None,
        grow: true,
    });
    children.push(UiNode::Text {
        id: "banana.context.footer".into(),
        text: "Gateway actions use Clevis grants, approval and audit.".into(),
        style: UiTextStyle::Small,
    });
    let root = UiNode::Panel {
        id: "banana.context.root".into(),
        title: None,
        tone: None,
        grow: true,
        padding: Some(16),
        max_width: None,
        align: None,
        elevated: false,
        children: vec![UiNode::Column {
            id: "banana.context.body".into(),
            gap: Some(2),
            children,
        }],
    };
    home_contribution(
        CONTEXT_SURFACE_ID,
        "Banana Context",
        UiSlot::Right,
        10,
        root,
    )
}

fn build_agent_contribution(ui: &UiState, bridge_error: Option<&str>) -> UiContribution {
    let banana_chat = ui
        .chats
        .get(BANANA_SINGLETON_SESSION_ID)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let banana_overlay = UiNode::Overlay {
        id: "banana.agent.entry".into(),
        x: Some(96),
        y: Some(10),
        width: 120,
        height: 102,
        anchor: UiAnchor::BottomLeft,
        z: 50,
        scale: None,
        opacity: None,
        action: Some("session.banana".into()),
        payload: Some(json!({"session_id": BANANA_SINGLETON_SESSION_ID})),
        animation: Some(UiAnimation {
            duration_ms: 260,
            easing: UiEasing::EaseOut,
        }),
        motion: None,
        follow: None,
        dismiss_action: None,
        children: vec![
            UiNode::Svg {
                id: "banana.agent.art".into(),
                src: banana_svg_uri().into(),
                alt: Some("Super Banana agent".into()),
                fit: UiImageFit::Contain,
                width: Some(78),
                height: Some(78),
                action: None,
                payload: None,
            },
            UiNode::Text {
                id: "banana.agent.label".into(),
                text: "Super Banana".into(),
                style: UiTextStyle::Small,
            },
        ],
    };
    let mut children = vec![banana_overlay];
    if ui.agent_expanded {
        let status = display_status(&banana_chat.status);
        let mut message_nodes = message_bubbles(
            &banana_chat.messages,
            "banana.agent.message",
            AGENT_OVERLAY_MESSAGES,
            280,
        );
        if message_nodes.is_empty() {
            message_nodes.push(UiNode::Text {
                id: "banana.agent.empty".into(),
                text: "Ask Super Banana to inspect, operate or control Clevis.".into(),
                style: UiTextStyle::Small,
            });
        }
        let mut panel_children = vec![
            UiNode::Row {
                id: "banana.agent.header".into(),
                gap: Some(2),
                children: vec![
                    UiNode::Image {
                        id: "banana.agent.avatar".into(),
                        src: banana_png_uri().into(),
                        alt: Some("Super Banana agent".into()),
                        fit: UiImageFit::Contain,
                        width: Some(28),
                        height: Some(28),
                        action: None,
                        payload: None,
                    },
                    UiNode::Column {
                        id: "banana.agent.header_text".into(),
                        gap: Some(0),
                        children: vec![
                            UiNode::Text {
                                id: "banana.agent.title".into(),
                                text: "Super Banana".into(),
                                style: UiTextStyle::Strong,
                            },
                            UiNode::Text {
                                id: "banana.agent.subtitle".into(),
                                text: "Super agent · banana-singleton".into(),
                                style: UiTextStyle::Small,
                            },
                        ],
                    },
                    UiNode::Spacer {
                        id: "banana.agent.header.spacer".into(),
                        size: None,
                        grow: true,
                    },
                    UiNode::Badge {
                        id: "banana.agent.status".into(),
                        text: status.into(),
                        tone: tone_for_chat_status(&banana_chat.status),
                    },
                    UiNode::Button {
                        id: "banana.agent.close".into(),
                        label: "×".into(),
                        action: "agent.collapse".into(),
                        payload: None,
                        tone: UiTone::Neutral,
                        selected: false,
                        disabled: false,
                        compact: true,
                    },
                ],
            },
            UiNode::Divider {
                id: "banana.agent.divider.top".into(),
            },
            UiNode::Scroll {
                id: "banana.agent.messages".into(),
                axis: UiScrollAxis::Vertical,
                grow: true,
                children: vec![UiNode::Column {
                    id: "banana.agent.messages.col".into(),
                    gap: Some(1),
                    children: message_nodes,
                }],
            },
        ];
        if !banana_chat.pending_confirmation.is_empty()
            && banana_chat.status == "awaiting_confirmation"
        {
            panel_children.push(UiNode::Panel {
                id: "banana.agent.pending_panel".into(),
                title: None,
                tone: Some(UiTone::Warning),
                grow: false,
                padding: Some(8),
                max_width: None,
                align: None,
                elevated: false,
                children: vec![UiNode::Column {
                    id: "banana.agent.pending.body".into(),
                    gap: Some(1),
                    children: vec![
                        UiNode::Text {
                            id: "banana.agent.pending".into(),
                            text: format!(
                                "Approval needed: {}",
                                truncate_bytes(
                                    &pending_summary(&banana_chat.pending_confirmation),
                                    260
                                )
                            ),
                            style: UiTextStyle::Small,
                        },
                        UiNode::Row {
                            id: "banana.agent.pending.actions".into(),
                            gap: Some(1),
                            children: vec![
                                UiNode::Button {
                                    id: "banana.agent.confirm".into(),
                                    label: "Confirm".into(),
                                    action: "agent.confirm".into(),
                                    payload: None,
                                    tone: UiTone::Warning,
                                    selected: false,
                                    disabled: false,
                                    compact: true,
                                },
                                UiNode::Button {
                                    id: "banana.agent.cancel".into(),
                                    label: "Cancel".into(),
                                    action: "agent.cancel".into(),
                                    payload: None,
                                    tone: UiTone::Neutral,
                                    selected: false,
                                    disabled: false,
                                    compact: true,
                                },
                            ],
                        },
                    ],
                }],
            });
        }
        if let Some(error) = &banana_chat.error {
            let text = if error.code == "CONFIRMATION_REQUIRED" {
                "Waiting for your approval before continuing.".to_string()
            } else if error.code == "CANCELLED" {
                "Stopped the pending action.".to_string()
            } else {
                truncate_bytes(&error.message, 240)
            };
            panel_children.push(UiNode::Panel {
                id: "banana.agent.error_panel".into(),
                title: None,
                tone: Some(if error.code == "CONFIRMATION_REQUIRED" {
                    UiTone::Warning
                } else {
                    UiTone::Danger
                }),
                grow: false,
                padding: Some(8),
                max_width: None,
                align: None,
                elevated: false,
                children: vec![UiNode::Text {
                    id: "banana.agent.error".into(),
                    text,
                    style: UiTextStyle::Small,
                }],
            });
        }
        if let Some(error) = bridge_error {
            panel_children.push(UiNode::Text {
                id: "banana.agent.bridge_error".into(),
                text: format!("Bridge error: {}", truncate_bytes(error, 300)),
                style: UiTextStyle::Small,
            });
        }
        panel_children.push(UiNode::Divider {
            id: "banana.agent.divider.bottom".into(),
        });
        panel_children.push(UiNode::TextInput {
            id: "banana.agent.input".into(),
            label: None,
            placeholder: Some("Message Super Banana…".into()),
            value: if banana_chat.input_clear_toggle {
                Some(String::new())
            } else {
                None
            },
            action: "agent.send".into(),
            change_action: Some("agent.draft".into()),
            payload: None,
            disabled: false,
            autofocus: true,
            escape_action: Some("agent.collapse".into()),
        });
        panel_children.push(UiNode::Row {
            id: "banana.agent.composer.row".into(),
            gap: Some(2),
            children: vec![
                UiNode::Text {
                    id: "banana.agent.composer.hint".into(),
                    text: "Enter to send · Esc to close".into(),
                    style: UiTextStyle::Small,
                },
                UiNode::Spacer {
                    id: "banana.agent.composer.spacer".into(),
                    size: None,
                    grow: true,
                },
                UiNode::Button {
                    id: "banana.agent.send".into(),
                    label: "Send".into(),
                    action: "agent.send".into(),
                    payload: Some(json!({"submit": "button"})),
                    tone: UiTone::Info,
                    selected: false,
                    disabled: false,
                    compact: false,
                },
            ],
        });
        let chat_panel = UiNode::Panel {
            id: "banana.agent.chat.panel".into(),
            title: None,
            tone: None,
            grow: true,
            padding: Some(12),
            max_width: None,
            align: None,
            elevated: true,
            children: panel_children,
        };
        children.push(UiNode::Overlay {
            id: "banana.agent.chat".into(),
            x: Some(0),
            y: Some(0),
            width: 380,
            height: 392,
            anchor: UiAnchor::TopLeft,
            z: 60,
            scale: None,
            opacity: None,
            action: None,
            payload: None,
            animation: Some(UiAnimation {
                duration_ms: 220,
                easing: UiEasing::EaseOut,
            }),
            motion: None,
            follow: Some("banana.agent.entry".into()),
            dismiss_action: Some("agent.collapse".into()),
            children: vec![chat_panel],
        });
    }
    let root = UiNode::Column {
        id: "banana.agent.root".into(),
        gap: Some(0),
        children,
    };
    home_contribution(AGENT_SURFACE_ID, "Super Banana", UiSlot::Center, 99, root)
}

fn build_all_contributions(shared: &Shared, state_status: &Value) -> Vec<(String, UiContribution)> {
    let bridge_error = shared.bridge_error_text();
    let ui = shared.lock_ui();
    vec![
        (
            SIDEBAR_SURFACE_ID.into(),
            build_sidebar_contribution(&ui, bridge_error.as_deref()),
        ),
        (
            HOME_SURFACE_ID.into(),
            build_chat_contribution(&ui, bridge_error.as_deref()),
        ),
        (
            CONTEXT_SURFACE_ID.into(),
            build_context_contribution(&ui, state_status, bridge_error.as_deref()),
        ),
        (
            AGENT_SURFACE_ID.into(),
            build_agent_contribution(&ui, bridge_error.as_deref()),
        ),
    ]
}

fn merged_status(shared: &Shared) -> Value {
    let mut status = shared.current_state_status();
    let ui = shared.lock_ui();
    let banana = ui
        .chats
        .get(BANANA_SINGLETON_SESSION_ID)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let active = ui.active_session_id.clone();
    let active_chat = if active.is_empty() {
        None
    } else {
        Some(chat_status_json(
            &active,
            &ui.chats.get(&active).cloned().unwrap_or_default(),
        ))
    };
    if !status.is_object() {
        status = json!({});
    }
    if let Some(map) = status.as_object_mut() {
        map.insert("plugin".into(), json!("agent-banana"));
        map.insert("renderer".into(), json!("/ui/render/r-gpui"));
        map.insert("transport".into(), json!("/ui/bridge"));
        map.insert(
            "published".into(),
            json!(shared.published.load(Ordering::Acquire)),
        );
        map.insert("bridge_error".into(), json!(shared.bridge_error_text()));
        map.insert(
            "active_session_id".into(),
            if active.is_empty() {
                Value::Null
            } else {
                json!(active)
            },
        );
        map.insert("active_chat".into(), json!(active_chat));
        map.insert("agent_expanded".into(), json!(ui.agent_expanded));
        map.insert(
            "chat".into(),
            chat_status_json(BANANA_SINGLETON_SESSION_ID, &banana),
        );
        map.insert("workspaces".into(), json!(ui.workspaces));
        map.insert("sessions".into(), json!(ui.sessions));
        map.insert("home_surface".into(), json!(HOME_SURFACE_ID));
        map.insert("sidebar_surface".into(), json!(SIDEBAR_SURFACE_ID));
        map.insert("context_surface".into(), json!(CONTEXT_SURFACE_ID));
        map.insert("agent_surface".into(), json!(AGENT_SURFACE_ID));
        map.insert("surfaces".into(), json!(ALL_SURFACE_IDS));
    }
    status
}

fn run_worker(shared: Arc<Shared>, instance_token: String) {
    let mut next_init_retry = Instant::now();
    let mut next_state_poll = Instant::now();
    let mut next_workspace_refresh = Instant::now();
    let mut next_publish = Instant::now();
    let mut next_heartbeat = Instant::now();
    let heartbeat_deadline = Instant::now() + Duration::from_millis(1200);
    let mut any_surface_published = false;
    let mut state_status: Option<Value> = None;

    while !shared.stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if !shared.lock_ui().initialized {
            if now >= next_init_retry {
                match initialize_ui(&shared) {
                    Ok(()) => {
                        shared.lock_ui().initialized = true;
                        next_workspace_refresh = Instant::now() + WORKSPACE_REFRESH_INTERVAL;
                    }
                    Err(error) => {
                        record_init_error(&shared, &error);
                        next_init_retry = Instant::now() + Duration::from_millis(1000);
                    }
                }
            }
        } else if now >= next_workspace_refresh {
            refresh_workspaces(&shared);
            ensure_active_normal_session(&shared);
            next_workspace_refresh = now + WORKSPACE_REFRESH_INTERVAL;
        }

        if now >= next_state_poll {
            state_status = Some(shared.current_state_status());
            next_state_poll = now + STATE_POLL_INTERVAL;
        }
        let status_snapshot = state_status
            .clone()
            .unwrap_or_else(|| shared.current_state_status());
        let contributions = build_all_contributions(&shared, &status_snapshot);
        for (surface_id, contribution) in contributions {
            if Instant::now() < next_publish {
                break;
            }
            let needs_publish = {
                let publish = shared.lock_publish();
                publish.published_contributions.get(&surface_id) != Some(&contribution)
            };
            if !needs_publish {
                continue;
            }
            if let Err(message) = clevis_ui::validate_contribution(&contribution) {
                set_bridge_error(&shared, Some(format!("INVALID_RESPONSE: {message}")));
                next_publish = Instant::now() + Duration::from_millis(500);
                break;
            }
            match publish_surface(&shared.host, &instance_token, &contribution) {
                Ok(()) => {
                    set_bridge_error(&shared, None);
                    shared.published.store(true, Ordering::Release);
                    any_surface_published = true;
                    shared
                        .lock_publish()
                        .published_contributions
                        .insert(surface_id, contribution);
                    next_heartbeat = Instant::now() + Duration::from_millis(300);
                }
                Err(error) => {
                    set_bridge_error(&shared, Some(format!("{}: {}", error.code, error.message)));
                    shared.published.store(false, Ordering::Release);
                    next_publish = Instant::now() + Duration::from_millis(500);
                    break;
                }
            }
        }

        if !shared.action_started.load(Ordering::Acquire)
            && Instant::now() < heartbeat_deadline
            && Instant::now() >= next_heartbeat
        {
            let cached: Vec<UiContribution> = shared
                .lock_publish()
                .published_contributions
                .values()
                .cloned()
                .collect();
            let mut heartbeat_ok = true;
            for contribution in cached {
                match publish_surface(&shared.host, &instance_token, &contribution) {
                    Ok(()) => {
                        any_surface_published = true;
                    }
                    Err(error) => {
                        set_bridge_error(
                            &shared,
                            Some(format!("{}: {}", error.code, error.message)),
                        );
                        shared.published.store(false, Ordering::Release);
                        heartbeat_ok = false;
                        break;
                    }
                }
            }
            if heartbeat_ok {
                set_bridge_error(&shared, None);
                shared.published.store(true, Ordering::Release);
            }
            next_heartbeat = Instant::now() + Duration::from_millis(300);
        }
        thread::sleep(TICK_INTERVAL);
    }

    if any_surface_published {
        for surface_id in ALL_SURFACE_IDS {
            let _ = remove_surface(&shared.host, &instance_token, surface_id);
        }
        shared.published.store(false, Ordering::Release);
    }
}

fn next_session_id(workspace_id: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let prefix: String = workspace_id.chars().take(40).collect();
    format!("{prefix}-s{millis:x}-{counter}")
}

fn select_normal_session(shared: &Shared, session_id: &str) -> Result<(), RpcError> {
    if session_id == BANANA_SINGLETON_SESSION_ID {
        return Err(RpcError::new(
            "BAD_REQUEST",
            "banana-singleton is the floating agent session; use session.banana",
        ));
    }
    ensure_chat_initialized(shared, session_id)?;
    let mut ui = shared.lock_ui();
    if ui.active_session_id != session_id {
        ui.active_session_id = session_id.to_string();
        let chat = ui.chats.entry(session_id.to_string()).or_default();
        chat.input_clear_toggle = !chat.input_clear_toggle;
        chat.draft.clear();
    }
    Ok(())
}

fn open_agent_chat(shared: &Shared, expanded: bool) -> Result<(), RpcError> {
    ensure_singleton(&shared.host)?;
    ensure_chat_initialized(shared, BANANA_SINGLETON_SESSION_ID)?;
    let mut ui = shared.lock_ui();
    ui.agent_expanded = expanded;
    Ok(())
}

fn create_session(shared: &Shared, workspace_id: &str) -> Result<String, RpcError> {
    let mut last_error: Option<RpcError> = None;
    for _ in 0..4 {
        let session_id = next_session_id(workspace_id);
        let request = SessionCreateRequest {
            workspace_id: workspace_id.to_string(),
            session_id: session_id.clone(),
            name: Some("New chat".into()),
            preset: AgentPreset::Normal,
        };
        match call_json::<_, SessionResponse>(
            &shared.host,
            rpc::imports::agent_workspace::PATH,
            rpc::imports::agent_workspace::SESSION_CREATE,
            &request,
        ) {
            Ok(response) => {
                refresh_workspaces(shared);
                ensure_chat_initialized(shared, &response.session.id)?;
                select_normal_session(shared, &response.session.id)?;
                return Ok(response.session.id);
            }
            Err(error) if error.code == "CONFLICT" => {
                last_error = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| RpcError::new("CONFLICT", "could not allocate session id")))
}

fn chat_target_session(shared: &Shared, surface_id: &str) -> Result<String, RpcError> {
    if surface_id != HOME_SURFACE_ID {
        return Err(RpcError::new(
            "BAD_REQUEST",
            "chat actions are only available on the project session chat",
        ));
    }
    let active = shared.lock_ui().active_session_id.clone();
    if active.is_empty() {
        return Err(RpcError::new(
            "BAD_REQUEST",
            "select or create a project session first",
        ));
    }
    Ok(active)
}

fn handle_ui_action(shared: &Shared, payload: &[u8]) -> Result<Vec<u8>, RpcError> {
    let request: ActionCallbackRequest = serde_json::from_slice(payload)
        .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
    shared.action_started.store(true, Ordering::Release);
    if !ALL_SURFACE_IDS.contains(&request.surface_id.as_str()) {
        return Err(RpcError::new("BAD_REQUEST", "unknown Banana surface"));
    }

    let mut draft_only = false;
    let result = match (request.node_id.as_str(), request.action.as_str()) {
        (_, "chat.draft") | (_, "agent.draft") => {
            let target = if request.action == "agent.draft" {
                BANANA_SINGLETON_SESSION_ID.to_string()
            } else {
                chat_target_session(shared, &request.surface_id)?
            };
            let text = match &request.value {
                Some(Value::String(text)) => text.clone(),
                _ => String::new(),
            };
            let mut ui = shared.lock_ui();
            ui.chats.entry(target).or_default().draft =
                truncate_bytes(&text, MAX_CHAT_MESSAGE_BYTES);
            draft_only = true;
            json!({"draft": true})
        }
        (_, "chat.send") | (_, "agent.send") => {
            let is_agent = request.action == "agent.send";
            let target = if is_agent {
                BANANA_SINGLETON_SESSION_ID.to_string()
            } else {
                chat_target_session(shared, &request.surface_id)?
            };
            let text = match &request.value {
                Some(Value::String(text)) => text.trim().to_string(),
                _ => {
                    let ui = shared.lock_ui();
                    ui.chats
                        .get(&target)
                        .map(|chat| chat.draft.trim().to_string())
                        .unwrap_or_default()
                }
            };
            if text.is_empty() {
                return Err(RpcError::new(
                    "BAD_REQUEST",
                    "chat message must not be empty",
                ));
            }
            if text.len() > MAX_CHAT_MESSAGE_BYTES {
                return Err(RpcError::new(
                    "BAD_REQUEST",
                    format!("chat message exceeds {MAX_CHAT_MESSAGE_BYTES} bytes"),
                ));
            }
            if is_agent {
                ensure_singleton(&shared.host)?;
            }
            {
                let mut ui = shared.lock_ui();
                let chat = ui.chats.entry(target.clone()).or_default();
                chat.status = "running".into();
                chat.error = None;
                chat.pending_confirmation.clear();
                chat.input_clear_toggle = !chat.input_clear_toggle;
                chat.draft.clear();
            }
            shared.queue_job(ChatJob::Submit {
                session_id: target,
                goal: text,
            })?;
            json!({"submitted": true})
        }
        (_, "chat.confirm") | (_, "agent.confirm") => {
            let target = if request.action == "agent.confirm" {
                BANANA_SINGLETON_SESSION_ID.to_string()
            } else {
                chat_target_session(shared, &request.surface_id)?
            };
            {
                let mut ui = shared.lock_ui();
                let chat = ui.chats.entry(target.clone()).or_default();
                if chat.pending_confirmation.is_empty() {
                    return Err(RpcError::new(
                        "BAD_REQUEST",
                        "no pending confirmation to confirm",
                    ));
                }
                chat.status = "running".into();
                chat.error = None;
            }
            shared.queue_job(ChatJob::Confirm { session_id: target })?;
            json!({"confirming": true})
        }
        (_, "chat.cancel") | (_, "agent.cancel") => {
            let target = if request.action == "agent.cancel" {
                BANANA_SINGLETON_SESSION_ID.to_string()
            } else {
                chat_target_session(shared, &request.surface_id)?
            };
            {
                let mut ui = shared.lock_ui();
                let chat = ui.chats.entry(target.clone()).or_default();
                if chat.pending_confirmation.is_empty() {
                    return Err(RpcError::new(
                        "BAD_REQUEST",
                        "no pending confirmation to cancel",
                    ));
                }
                chat.status = "running".into();
                chat.error = None;
            }
            shared.queue_job(ChatJob::Cancel { session_id: target })?;
            json!({"cancelling": true})
        }
        (_, "session.banana") => {
            let expanded = !shared.lock_ui().agent_expanded;
            open_agent_chat(shared, expanded)?;
            json!({"expanded": expanded, "session_id": BANANA_SINGLETON_SESSION_ID})
        }
        (_, "agent.open") => {
            open_agent_chat(shared, true)?;
            json!({"expanded": true, "session_id": BANANA_SINGLETON_SESSION_ID})
        }
        (_, "agent.collapse") => {
            shared.lock_ui().agent_expanded = false;
            json!({"expanded": false, "session_id": BANANA_SINGLETON_SESSION_ID})
        }
        (_, "session.select") => {
            let session_id = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("session_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    RpcError::new("BAD_REQUEST", "session.select requires session_id payload")
                })?
                .to_string();
            let known = shared
                .lock_ui()
                .sessions
                .iter()
                .any(|session| session.id == session_id);
            if !known {
                refresh_workspaces(shared);
                let known = shared
                    .lock_ui()
                    .sessions
                    .iter()
                    .any(|session| session.id == session_id);
                if !known {
                    return Err(RpcError::new(
                        "NOT_FOUND",
                        format!("unknown session {session_id}"),
                    ));
                }
            }
            select_normal_session(shared, &session_id)?;
            json!({"session_id": session_id, "active_session_id": session_id, "focused": true})
        }
        (_, "session.new") => {
            let workspace_id = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("workspace_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    RpcError::new("BAD_REQUEST", "session.new requires workspace_id payload")
                })?
                .to_string();
            let session_id = create_session(shared, &workspace_id)?;
            json!({"session_id": session_id, "active_session_id": session_id, "focused": true})
        }
        _ => return Err(RpcError::new("BAD_REQUEST", "unknown Banana UI action")),
    };

    if draft_only {
        let response = ActionCallbackResponse {
            result: Some(result),
            updated: None,
        };
        return serde_json::to_vec(&response)
            .map_err(|error| RpcError::new("ENCODE", error.to_string()));
    }

    let state_status = shared.current_state_status();
    let built = build_all_contributions(shared, &state_status);
    let mut updated = None;
    {
        let mut publish = shared.lock_publish();
        for (surface_id, contribution) in built {
            clevis_ui::validate_contribution(&contribution)
                .map_err(|message| RpcError::new("INVALID_RESPONSE", message))?;
            if surface_id == request.surface_id {
                updated = Some(contribution.clone());
                publish
                    .published_contributions
                    .insert(surface_id, contribution);
            } else if publish.published_contributions.get(&surface_id) != Some(&contribution) {
                publish.published_contributions.remove(&surface_id);
            }
        }
    }
    let updated = updated.ok_or_else(|| RpcError::new("BAD_REQUEST", "unknown Banana surface"))?;
    shared.published.store(true, Ordering::Release);
    let response = ActionCallbackResponse {
        result: Some(result),
        updated: Some(updated),
    };
    serde_json::to_vec(&response).map_err(|error| RpcError::new("ENCODE", error.to_string()))
}

fn generate_instance_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}-{:x}", std::process::id())
}

struct BananaPlugin {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    executor: Option<JoinHandle<()>>,
}

impl BananaPlugin {
    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.shared
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(executor) = self.executor.take() {
            let _ = executor.join();
        }
    }
}

impl Drop for BananaPlugin {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Plugin for BananaPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        let host = Arc::new(HostBridge(host));
        let shared = Arc::new(Shared {
            host,
            ui: Mutex::new(UiState::default()),
            state_status: Mutex::new(None),
            jobs: Mutex::new(None),
            published: AtomicBool::new(false),
            bridge_error: Mutex::new(None),
            publish: Mutex::new(PublishState::default()),
            action_started: AtomicBool::new(false),
            stop: Arc::new(AtomicBool::new(false)),
        });
        let (job_tx, job_rx) = mpsc::channel();
        *shared
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(job_tx);
        let executor = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("agent-banana-chat".into())
                .spawn(move || run_executor(shared, job_rx))
                .map_err(|error| RpcError::new("THREAD_ERROR", error.to_string()))?
        };
        let worker = {
            let shared = Arc::clone(&shared);
            let token = generate_instance_token();
            thread::Builder::new()
                .name("agent-banana-ui".into())
                .spawn(move || run_worker(shared, token))
                .map_err(|error| RpcError::new("THREAD_ERROR", error.to_string()))?
        };
        Ok(Self {
            shared,
            worker: Some(worker),
            executor: Some(executor),
        })
    }

    fn health(&mut self) -> Result<(), RpcError> {
        if self.shared.stop.load(Ordering::Acquire) {
            return Err(RpcError::new("UNAVAILABLE", "Banana coordinator stopped"));
        }
        if self
            .worker
            .as_ref()
            .map(|worker| worker.is_finished())
            .unwrap_or(true)
        {
            return Err(RpcError::new("UNAVAILABLE", "Banana worker stopped"));
        }
        if self
            .executor
            .as_ref()
            .map(|executor| executor.is_finished())
            .unwrap_or(true)
        {
            return Err(RpcError::new("UNAVAILABLE", "Banana executor stopped"));
        }
        Ok(())
    }

    fn deactivate(&mut self) {
        self.shutdown();
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::ui_agent_banana::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-banana interface"));
        }
        match request.method.as_str() {
            method if method == rpc::provides::ui_agent_banana::STATUS => {
                let status = merged_status(&self.shared);
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana::EVENT => self.shared.host.invoke(
                rpc::imports::ui_agent_banana_state::PATH,
                rpc::imports::ui_agent_banana_state::EVENT,
                request.payload,
            ),
            method if method == rpc::provides::ui_agent_banana::FLY_TO => {
                let reply = self.shared.host.invoke(
                    rpc::imports::ui_agent_banana_state::PATH,
                    rpc::imports::ui_agent_banana_state::FLY_TO,
                    request.payload,
                )?;
                if let Ok(status) = serde_json::from_slice::<Value>(&reply) {
                    self.shared.set_cached_state(&status);
                }
                Ok(reply)
            }
            method if method == rpc::provides::ui_agent_banana::CANCEL => {
                let reply = self.shared.host.invoke(
                    rpc::imports::ui_agent_banana_state::PATH,
                    rpc::imports::ui_agent_banana_state::CANCEL,
                    request.payload,
                )?;
                if let Ok(status) = serde_json::from_slice::<Value>(&reply) {
                    self.shared.set_cached_state(&status);
                }
                Ok(reply)
            }
            method if method == rpc::provides::ui_agent_banana::UI_ACTION => {
                handle_ui_action(&self.shared, &request.payload)
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-banana method")),
        }
    }
}

export_plugin!(BananaPlugin, "agent-banana", "0.1.0");

#[cfg(test)]
mod tests {
    use super::*;
    use agent_contracts::ContextToolCall;

    fn state_json(state: &str, x: f64, y: f64) -> Value {
        json!({
            "plugin": "agent-banana-state",
            "state": state,
            "position": {"x": x, "y": y},
            "thought": "planning",
            "last_error": Value::Null,
            "session_id": "banana-singleton",
            "preset": "banana",
        })
    }

    fn entry(role: ContextRole, content: &str) -> ContextEntry {
        ContextEntry {
            session_id: BANANA_SINGLETON_SESSION_ID.into(),
            sequence: 1,
            role,
            content: content.into(),
            preset: Some(AgentPreset::Banana),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,
        }
    }

    fn sample_ui() -> UiState {
        let mut ui = UiState {
            initialized: true,
            active_session_id: "ws-demo-s1".into(),
            agent_expanded: true,
            ..UiState::default()
        };
        ui.workspaces.push(WorkspaceView {
            id: "ws-demo".into(),
            name: "Demo Project".into(),
            dir_path: "/tmp/demo".into(),
        });
        ui.sessions.push(SessionView {
            id: "ws-demo-s1".into(),
            workspace_id: Some("ws-demo".into()),
            preset: AgentPreset::Normal,
            name: Some("Release checklist".into()),
        });
        ui.chats.insert(
            BANANA_SINGLETON_SESSION_ID.into(),
            ChatState {
                initialized: true,
                messages: vec![
                    ChatMessageView {
                        role: "user".into(),
                        text: "hello super banana".into(),
                    },
                    ChatMessageView {
                        role: "assistant".into(),
                        text: "mock: completed".into(),
                    },
                ],
                status: "completed".into(),
                ..ChatState::default()
            },
        );
        ui.chats.insert(
            "ws-demo-s1".into(),
            ChatState {
                initialized: true,
                messages: vec![ChatMessageView {
                    role: "user".into(),
                    text: "hello normal".into(),
                }],
                status: "ready".into(),
                ..ChatState::default()
            },
        );
        ui
    }

    fn walk(node: &UiNode) -> Vec<&UiNode> {
        let mut nodes = vec![node];
        for child in node.children() {
            nodes.extend(walk(child));
        }
        nodes
    }

    fn find_node<'a>(contribution: &'a UiContribution, id: &str) -> Option<&'a UiNode> {
        walk(&contribution.root)
            .into_iter()
            .find(|node| node.id() == id)
    }

    fn visible_text(contribution: &UiContribution) -> String {
        walk(&contribution.root)
            .into_iter()
            .filter_map(|node| match node {
                UiNode::Text { text, .. } => Some(text.clone()),
                UiNode::Button { label, .. } => Some(label.clone()),
                UiNode::ListItem {
                    title, subtitle, ..
                } => Some(format!(
                    "{} {}",
                    title,
                    subtitle.as_deref().unwrap_or_default()
                )),
                UiNode::KeyValue { label, value, .. } => Some(format!("{label} {value}")),
                UiNode::TextInput {
                    label, placeholder, ..
                } => Some(format!(
                    "{} {}",
                    label.as_deref().unwrap_or_default(),
                    placeholder.as_deref().unwrap_or_default()
                )),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase()
    }

    #[test]
    fn sidebar_lists_projects_and_banana_floating_chat_without_pet_labels() {
        let ui = sample_ui();
        let sidebar = build_sidebar_contribution(&ui, None);
        clevis_ui::validate_contribution(&sidebar).unwrap();
        assert_eq!(sidebar.surface_id, SIDEBAR_SURFACE_ID);
        assert_eq!(sidebar.slot, UiSlot::Left);
        assert_eq!(sidebar.chrome, Some(UiChrome::Plain));
        let rendered = serde_json::to_string(&sidebar).unwrap();
        for needle in [
            "Super Banana",
            "Floating chat",
            "Demo Project",
            "Release checklist",
            "data:image/png;base64,",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
        let UiNode::ListItem { action, .. } = find_node(&sidebar, "banana.sidebar.banana").unwrap()
        else {
            panic!("banana entry");
        };
        assert_eq!(action, "session.banana");
        let visible = visible_text(&sidebar);
        assert!(!visible.contains("pet"));
        assert!(!visible.contains("mascot"));
        assert!(!visible.contains("clicks"));
    }

    #[test]
    fn home_center_is_project_session_chat_with_codex_composer() {
        let ui = sample_ui();
        let chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&chat).unwrap();
        assert_eq!(chat.surface_id, HOME_SURFACE_ID);
        assert_eq!(chat.slot, UiSlot::Center);
        assert_eq!(chat.chrome, Some(UiChrome::Plain));
        let rendered = serde_json::to_string(&chat).unwrap();
        for needle in [
            "Release checklist",
            "banana.messages",
            "banana.input",
            "banana.send",
            "banana.chat.status",
            "hello normal",
            "normal",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
        assert!(matches!(
            find_node(&chat, "banana.messages").unwrap(),
            UiNode::Scroll { grow: true, .. }
        ));
        let UiNode::TextInput {
            action,
            change_action,
            autofocus,
            escape_action,
            ..
        } = find_node(&chat, "banana.input").unwrap()
        else {
            panic!("input");
        };
        assert_eq!(action, "chat.send");
        assert_eq!(change_action.as_deref(), Some("chat.draft"));
        assert!(*autofocus);
        assert!(escape_action.is_none());
        assert!(!rendered.contains("hello super banana"));
    }

    #[test]
    fn floating_agent_overlay_is_draggable_banana_with_followed_polished_chat() {
        let ui = sample_ui();
        let agent = build_agent_contribution(&ui, None);
        clevis_ui::validate_contribution(&agent).unwrap();
        assert_eq!(agent.surface_id, AGENT_SURFACE_ID);
        assert_eq!(agent.chrome, Some(UiChrome::Plain));
        let root_children = agent.root.children();
        assert_eq!(root_children.len(), 2);
        let UiNode::Overlay {
            id,
            follow,
            dismiss_action,
            action,
            width,
            height,
            ..
        } = &root_children[0]
        else {
            panic!("banana overlay");
        };
        assert_eq!(id, "banana.agent.entry");
        assert!(follow.is_none());
        assert!(dismiss_action.is_none());
        assert_eq!(action.as_deref(), Some("session.banana"));
        assert_eq!((*width, *height), (120, 102));
        let UiNode::Overlay {
            id: chat_id,
            follow: chat_follow,
            dismiss_action: chat_dismiss,
            action: chat_action,
            children: chat_children,
            ..
        } = &root_children[1]
        else {
            panic!("chat overlay");
        };
        assert_eq!(chat_id, "banana.agent.chat");
        assert_eq!(chat_follow.as_deref(), Some("banana.agent.entry"));
        assert_eq!(chat_dismiss.as_deref(), Some("agent.collapse"));
        assert!(chat_action.is_none());
        assert_eq!(chat_children.len(), 1);
        let rendered = serde_json::to_string(&agent).unwrap();
        for needle in [
            "banana.agent.input",
            "banana.agent.send",
            "banana.agent.status",
            "banana.agent.messages",
            "hello super banana",
            "Completed",
            "Super agent · banana-singleton",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
        let UiNode::TextInput {
            action,
            change_action,
            escape_action,
            autofocus,
            ..
        } = find_node(&agent, "banana.agent.input").unwrap()
        else {
            panic!("agent input");
        };
        assert_eq!(action, "agent.send");
        assert_eq!(change_action.as_deref(), Some("agent.draft"));
        assert_eq!(escape_action.as_deref(), Some("agent.collapse"));
        assert!(*autofocus);
        let visible = visible_text(&agent);
        assert!(!visible.contains("pet"));
        assert!(!visible.contains("mascot"));
        assert!(!visible.contains("clicks"));
    }

    #[test]
    fn collapsed_agent_overlay_keeps_only_banana_and_conversation_is_retained() {
        let mut ui = sample_ui();
        ui.agent_expanded = false;
        let agent = build_agent_contribution(&ui, None);
        clevis_ui::validate_contribution(&agent).unwrap();
        assert_eq!(agent.root.children().len(), 1);
        assert!(find_node(&agent, "banana.agent.chat").is_none());
        assert!(find_node(&agent, "banana.agent.entry").is_some());
        assert_eq!(ui.chats[BANANA_SINGLETON_SESSION_ID].messages.len(), 2);
    }

    #[test]
    fn context_shows_normal_session_and_banana_entry_without_settings_surface() {
        let ui = sample_ui();
        let context = build_context_contribution(&ui, &state_json("idle", 0.0, 0.0), None);
        clevis_ui::validate_contribution(&context).unwrap();
        let rendered = serde_json::to_string(&context).unwrap();
        for needle in [
            "Release checklist",
            "Demo Project",
            "UI tools only",
            "SUPER BANANA",
            "banana.context.banana.open",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
        assert!(!ALL_SURFACE_IDS.contains(&"banana.panel"));
    }

    #[test]
    fn history_derivation_filters_tools_and_detects_pending_calls() {
        let mut user = entry(ContextRole::User, "hello");
        user.sequence = 1;
        let mut assistant_calls = entry(ContextRole::Assistant, "");
        assistant_calls.sequence = 2;
        assistant_calls.tool_calls = Some(vec![
            ContextToolCall {
                id: "call_1".into(),
                name: "list".into(),
                arguments: json!({}),
            },
            ContextToolCall {
                id: "call_2".into(),
                name: "type".into(),
                arguments: json!({"target": "banana.input", "text": "hi"}),
            },
        ]);
        let mut tool = entry(ContextRole::Tool, "{\"ok\":true}");
        tool.sequence = 3;
        tool.tool_call_id = Some("call_1".into());
        tool.name = Some("list".into());
        let entries = vec![user.clone(), assistant_calls.clone(), tool.clone()];
        let messages = derive_messages(&entries);
        assert_eq!(
            messages,
            vec![ChatMessageView {
                role: "user".into(),
                text: "hello".into()
            }]
        );
        let pending = pending_from_entries(&entries);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "call_2");
        assert_eq!(pending[0].name, "type");

        let mut final_assistant = entry(ContextRole::Assistant, "done");
        final_assistant.sequence = 4;
        let messages = derive_messages(&[user, assistant_calls, tool, final_assistant]);
        assert_eq!(
            messages,
            vec![
                ChatMessageView {
                    role: "user".into(),
                    text: "hello".into()
                },
                ChatMessageView {
                    role: "assistant".into(),
                    text: "done".into()
                }
            ]
        );
        let mut all_done = entries.clone();
        let mut second_tool = entry(ContextRole::Tool, "{\"ok\":true}");
        second_tool.tool_call_id = Some("call_2".into());
        all_done.push(second_tool);
        assert!(pending_from_entries(&all_done).is_empty());
    }

    #[test]
    fn status_mapping_display_and_preset_helpers() {
        assert_eq!(run_status_str(RunStatus::Completed), "completed");
        assert_eq!(
            run_status_str(RunStatus::AwaitingConfirmation),
            "awaiting_confirmation"
        );
        assert_eq!(run_status_str(RunStatus::Cancelled), "cancelled");
        assert_eq!(
            tone_for_chat_status("awaiting_confirmation"),
            UiTone::Warning
        );
        assert_eq!(tone_for_chat_status("completed"), UiTone::Success);
        assert_eq!(tone_for_chat_status("error"), UiTone::Danger);
        assert_eq!(display_status("running"), "Working…");
        assert_eq!(display_status("awaiting_confirmation"), "Needs approval");
        assert_eq!(display_status("completed"), "Completed");
        let trunc = truncate_bytes("你好世界", 7);
        assert!(trunc.ends_with('…'));
        assert_eq!(preset_for_session("banana-singleton"), AgentPreset::Banana);
        assert_eq!(preset_for_session("ws-demo-s1"), AgentPreset::Normal);
    }

    #[test]
    fn chat_status_json_reports_banana_and_normal_scope() {
        let mut chat = ChatState::default();
        chat.status = "ready".into();
        chat.messages.push(ChatMessageView {
            role: "user".into(),
            text: "hello".into(),
        });
        let banana = chat_status_json("banana-singleton", &chat);
        assert_eq!(banana["session_id"], "banana-singleton");
        assert_eq!(banana["preset"], "banana");
        assert_eq!(banana["history_source"], "/agent/context");
        let normal = chat_status_json("ws-demo-s1", &chat);
        assert_eq!(normal["session_id"], "ws-demo-s1");
        assert_eq!(normal["preset"], "normal");
    }

    #[test]
    fn embedded_assets_match_approved_files_and_fit_media_limits() {
        assert!(BANANA_SVG.starts_with(b"<svg"));
        assert!(BANANA_SVG.len() <= clevis_ui::MAX_MEDIA_BYTES);
        assert!(BANANA_PNG.starts_with(b"\x89PNG"));
        assert!(BANANA_PNG.len() <= clevis_ui::MAX_MEDIA_BYTES);
        clevis_ui::validate_svg_bytes(BANANA_SVG).unwrap();
        clevis_ui::validate_png_bytes(BANANA_PNG).unwrap();
    }

    #[test]
    fn next_session_ids_are_valid_and_unique() {
        let first = next_session_id("ws-demo");
        let second = next_session_id("ws-demo");
        assert_ne!(first, second);
        assert!(first.starts_with("ws-demo-s"));
        assert!(first.len() <= 256);
        assert!(!first.chars().any(char::is_control));
    }
}
