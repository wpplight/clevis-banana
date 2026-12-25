#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;
mod home_ui;
mod model_ui;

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
    RemoveRequest, UiChrome, UiContribution, UiNode, UiSlot, UiTone, UI_PROTOCOL_VERSION,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const HOME_SURFACE_ID: &str = "banana.home";
const SIDEBAR_SURFACE_ID: &str = "banana.home.sidebar";
const AGENT_SURFACE_ID: &str = "banana.agent";
const MODELS_SURFACE_ID: &str = "banana.models";
/// /common/storage path under the Banana plugin's mount where clipboard
/// images are stored by the renderer / model plugin.
const IMAGE_STORAGE_PATH: &str = "/ui/agent-banana/images";
/// The floating banana overlay is temporarily hidden from the home shell; the
/// surface id, builder and action handlers stay in place so it can be
/// re-enabled later without touching the backend paths.
const BANANA_OVERLAY_ENABLED: bool = false;
const ALL_SURFACE_IDS: [&str; 3] = [SIDEBAR_SURFACE_ID, HOME_SURFACE_ID, MODELS_SURFACE_ID];
const TICK_INTERVAL: Duration = Duration::from_millis(33);
const WORKSPACE_REFRESH_INTERVAL: Duration = Duration::from_millis(750);
const MAX_CHAT_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_DISPLAY_MESSAGES: usize = 30;
const MAX_UI_MESSAGES: usize = 30;
const AGENT_OVERLAY_MESSAGES: usize = 6;
const MAX_STORED_MESSAGE_BYTES: usize = 4000;
const MAX_TOOL_RESULT_BYTES: usize = 800;
const MAX_UI_MESSAGE_BYTES: usize = 2000;
const LIVE_HISTORY_POLL_INTERVAL: Duration = Duration::from_millis(150);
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

fn fetch_history_limited(
    host: &HostBridge,
    session_id: &str,
    limit: Option<usize>,
) -> Result<Vec<ContextEntry>, RpcError> {
    let request = ContextHistoryRequest {
        session_id: session_id.to_string(),
        limit,
    };
    let response: ContextHistoryResponse = call_json(
        host,
        rpc::imports::agent_context::PATH,
        rpc::imports::agent_context::HISTORY,
        &request,
    )?;
    Ok(response.entries)
}

fn fetch_history(host: &HostBridge, session_id: &str) -> Result<Vec<ContextEntry>, RpcError> {
    fetch_history_limited(host, session_id, None)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ChatImageView {
    #[serde(default)]
    key: String,
    #[serde(default)]
    mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data_uri: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct ChatToolCallView {
    id: String,
    name: String,
    #[serde(default)]
    arguments: Value,
    #[serde(default)]
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct ChatMessageView {
    role: String,
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<ChatImageView>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    reasoning: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<ChatToolCallView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PendingImageView {
    pub key: String,
    pub mime: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub data_uri: String,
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
    last_run_ms: Option<u64>,
    input_clear_toggle: bool,
    draft: String,
    pending_images: Vec<PendingImageView>,
    model_stream: Option<model_ui::ModelStreamView>,
    /// Local echo of the submitted user message shown until the context
    /// history has persisted the same user entry.
    optimistic_user: Option<ChatMessageView>,
    last_history_poll: Option<Instant>,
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
            last_run_ms: None,
            input_clear_toggle: false,
            draft: String::new(),
            pending_images: Vec::new(),
            model_stream: None,
            optimistic_user: None,
            last_history_poll: None,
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
    /// Active-service dependencies missing at runtime (for example the
    /// optional `/common/clevis-gateway` capability behind `clevis.*` tools).
    missing_dependencies: Vec<String>,
    model: model_ui::ModelUiState,
    model_selections: HashMap<String, model_ui::ModelSelectionView>,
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
            missing_dependencies: Vec::new(),
            model: model_ui::ModelUiState::default(),
            model_selections: HashMap::new(),
        }
    }
}

enum ChatJob {
    Submit {
        session_id: String,
        goal: String,
        images: Vec<agent_contracts::ContextImage>,
    },
    Confirm {
        session_id: String,
    },
    Cancel {
        session_id: String,
    },
}

struct Shared {
    host: Arc<HostBridge>,
    ui: Mutex<UiState>,
    state_status: Mutex<Option<Value>>,
    jobs: Mutex<Option<Sender<ChatJob>>>,
    published: AtomicBool,
    bridge_error: Mutex<Option<String>>,
    /// In-memory data-URI cache for storage-backed image attachments.
    image_uris: Mutex<HashMap<String, String>>,
    publish: Mutex<PublishState>,
    action_started: AtomicBool,
    generation: AtomicU64,
    stop: Arc<AtomicBool>,
}

#[derive(Default)]
struct PublishState {
    published_contributions: HashMap<String, UiContribution>,
}

impl Shared {
    fn image_data_uri(&self, key: &str) -> Option<String> {
        if let Some(uri) = self
            .image_uris
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(key)
            .cloned()
        {
            return Some(uri);
        }
        let bytes = self.storage_get_image(key)?;
        let uri = clevis_ui::png_data_uri(&bytes);
        self.image_uris
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(key.to_string(), uri.clone());
        Some(uri)
    }

    fn storage_get_image(&self, key: &str) -> Option<Vec<u8>> {
        if key.is_empty() || key.len() > 96 {
            return None;
        }
        let client = rpc::imports::common_storage::Client::new(&self.host.0);
        let response = client
            .get(&rpc::types::StorageGetRequest {
                path: IMAGE_STORAGE_PATH.into(),
                key: key.into(),
            })
            .ok()?;
        if !response.found || response.payload.is_empty() {
            return None;
        }
        if response.payload.len() > 96 * 1024
            || clevis_ui::validate_png_bytes(&response.payload).is_err()
        {
            return None;
        }
        Some(response.payload)
    }

    /// Copies a pasted PNG into the model plugin's /common/storage mount so
    /// provider requests can resolve its bytes without embedding base64 in
    /// session messages. Base64 appears only transiently on this RPC.
    fn store_model_image(&self, key: &str, png: &[u8]) -> Result<(), String> {
        let payload = serde_json::to_vec(&json!({
            "key": key,
            "mime": "image/png",
            "data_base64": clevis_ui::encode_base64(png),
        }))
        .map_err(|error| error.to_string())?;
        let client = rpc::imports::agent_model::Client::new(&self.host.0);
        let reply = client
            .image_store(payload)
            .map_err(|error| format!("{}: {}", error.code, error.message))?;
        let value: Value = serde_json::from_slice(&reply).map_err(|error| error.to_string())?;
        if value.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(())
        } else {
            Err(format!("model image_store rejected key {key}"))
        }
    }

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

fn message_images(entry: &ContextEntry) -> Vec<ChatImageView> {
    entry
        .images
        .as_ref()
        .map(|images| {
            images
                .iter()
                .map(|image| ChatImageView {
                    key: image.key.clone(),
                    mime: image.mime.clone(),
                    width: image.width,
                    height: image.height,
                    data_uri: None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn attach_image_uris(shared: &Shared, messages: &mut [ChatMessageView]) {
    for message in messages {
        for image in &mut message.images {
            if image.data_uri.is_none() {
                image.data_uri = shared.image_data_uri(&image.key);
            }
        }
    }
}

fn derive_messages(entries: &[ContextEntry]) -> Vec<ChatMessageView> {
    let mut messages: Vec<ChatMessageView> = Vec::new();
    let mut call_index: HashMap<String, (usize, usize)> = HashMap::new();
    for entry in entries {
        match entry.role {
            ContextRole::User => {
                let images = message_images(entry);
                if !entry.content.trim().is_empty() || !images.is_empty() {
                    messages.push(ChatMessageView {
                        role: "user".into(),
                        text: truncate_bytes(entry.content.trim(), MAX_STORED_MESSAGE_BYTES),
                        images,
                        reasoning: String::new(),
                        tool_calls: Vec::new(),
                    });
                }
            }
            ContextRole::Assistant => {
                let text = truncate_bytes(entry.content.trim(), MAX_STORED_MESSAGE_BYTES);
                let reasoning = entry
                    .reasoning
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| truncate_bytes(value, MAX_STORED_MESSAGE_BYTES))
                    .unwrap_or_default();
                let images = message_images(entry);
                let calls: Vec<ChatToolCallView> = entry
                    .tool_calls
                    .as_ref()
                    .map(|calls| {
                        calls
                            .iter()
                            .map(|call| ChatToolCallView {
                                id: call.id.clone(),
                                name: call.name.clone(),
                                arguments: call.arguments.clone(),
                                status: "pending".into(),
                                duration_ms: None,
                                result: None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if text.is_empty() && reasoning.is_empty() && calls.is_empty() && images.is_empty()
                {
                    continue;
                }
                let message_index = messages.len();
                for (call_position, call) in calls.iter().enumerate() {
                    if !call.id.is_empty() {
                        call_index.insert(call.id.clone(), (message_index, call_position));
                    }
                }
                messages.push(ChatMessageView {
                    role: "assistant".into(),
                    text,
                    images,
                    reasoning,
                    tool_calls: calls,
                });
            }
            ContextRole::Tool => {
                let status = if entry.is_error == Some(true) {
                    "error"
                } else {
                    "completed"
                };
                let result = truncate_bytes(entry.content.trim(), MAX_TOOL_RESULT_BYTES);
                let call_id = entry.tool_call_id.clone().unwrap_or_default();
                if let Some((message_index, call_position)) = call_index.get(&call_id).copied() {
                    if let Some(message) = messages.get_mut(message_index) {
                        if let Some(call) = message.tool_calls.get_mut(call_position) {
                            call.status = status.into();
                            call.duration_ms = entry.duration_ms;
                            call.result = Some(result);
                            if call.name.is_empty() {
                                call.name = entry.name.clone().unwrap_or_else(|| "tool".into());
                            }
                        }
                    }
                } else {
                    // Orphan tool results (for example after history truncation)
                    // stay visible as a standalone tool card instead of being
                    // treated as plain assistant text or dropped.
                    messages.push(ChatMessageView {
                        role: "tool".into(),
                        text: String::new(),
                        images: Vec::new(),
                        reasoning: String::new(),
                        tool_calls: vec![ChatToolCallView {
                            id: call_id,
                            name: entry.name.clone().unwrap_or_else(|| "tool".into()),
                            arguments: Value::Null,
                            status: status.into(),
                            duration_ms: entry.duration_ms,
                            result: Some(result),
                        }],
                    });
                }
            }
            ContextRole::System => {}
        }
    }
    let skip = messages.len().saturating_sub(MAX_DISPLAY_MESSAGES);
    messages.into_iter().skip(skip).collect()
}

fn optimistic_matches_committed(
    messages: &[ChatMessageView],
    optimistic: &ChatMessageView,
) -> bool {
    messages.iter().rev().take(3).any(|message| {
        message.role == optimistic.role
            && message.text == optimistic.text
            && message.images.len() == optimistic.images.len()
            && message
                .images
                .iter()
                .zip(optimistic.images.iter())
                .all(|(left, right)| left.key == right.key)
    })
}

fn apply_live_messages(chat: &mut ChatState, mut derived: Vec<ChatMessageView>) {
    if let Some(optimistic) = chat.optimistic_user.as_ref() {
        if optimistic_matches_committed(&derived, optimistic) {
            chat.optimistic_user = None;
        } else {
            derived.push(optimistic.clone());
        }
    }
    chat.messages = derived;
}

fn poll_live_history(shared: &Shared) {
    let now = Instant::now();
    let due: Vec<String> = {
        let mut ui = shared.lock_ui();
        let mut due = Vec::new();
        for (session_id, chat) in ui.chats.iter_mut() {
            if !matches!(chat.status.as_str(), "running" | "stopping") {
                continue;
            }
            if let Some(last) = chat.last_history_poll {
                if now.duration_since(last) < LIVE_HISTORY_POLL_INTERVAL {
                    continue;
                }
            }
            chat.last_history_poll = Some(now);
            due.push(session_id.clone());
        }
        due
    };
    for session_id in due {
        let Ok(entries) = fetch_history_limited(&shared.host, &session_id, Some(60)) else {
            continue;
        };
        let mut derived = derive_messages(&entries);
        attach_image_uris(shared, &mut derived);
        let mut ui = shared.lock_ui();
        let Some(chat) = ui.chats.get_mut(&session_id) else {
            continue;
        };
        if !matches!(chat.status.as_str(), "running" | "stopping") {
            continue;
        }
        apply_live_messages(chat, derived);
    }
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
        "model_stream": chat.model_stream,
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

fn refresh_dependencies(shared: &Shared) {
    let reply = match shared.host.invoke(
        rpc::imports::agent_runtime::PATH,
        rpc::imports::agent_runtime::STATUS,
        b"{}".to_vec(),
    ) {
        Ok(reply) => reply,
        Err(_) => return,
    };
    let status: agent_contracts::RuntimeStatus = match serde_json::from_slice(&reply) {
        Ok(status) => status,
        Err(_) => return,
    };
    let mut missing: Vec<String> = status
        .unavailable_tools
        .iter()
        .filter_map(|tool| tool.dependency.clone())
        .collect();
    missing.sort();
    missing.dedup();
    let mut ui = shared.lock_ui();
    if ui.missing_dependencies != missing {
        ui.missing_dependencies = missing;
    }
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
    let mut messages = derive_messages(&entries);
    attach_image_uris(shared, &mut messages);
    chat.messages = messages;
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
        .find(|message| message.role == "assistant" && !message.text.trim().is_empty())
        .map(|message| message.text.clone());
    chat.initialized = true;
    Ok(())
}

fn ensure_active_normal_session(shared: &Shared) {
    let candidate = {
        let ui = shared.lock_ui();
        // Keep an explicitly selected normal session OR the Super Banana
        // direct chat (banana-singleton) active; otherwise fall back to the
        // first normal project session.
        let valid = !ui.active_session_id.is_empty()
            && (ui.active_session_id == BANANA_SINGLETON_SESSION_ID
                || ui.sessions.iter().any(|session| {
                    session.id == ui.active_session_id && session.preset == AgentPreset::Normal
                }));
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
    model_ui::refresh_model_state(shared);
    Ok(())
}

fn process_chat_job(shared: &Shared, job: ChatJob) {
    let selection_session = match &job {
        ChatJob::Submit { session_id, .. }
        | ChatJob::Confirm { session_id }
        | ChatJob::Cancel { session_id } => session_id.clone(),
    };
    let selection = {
        let ui = shared.lock_ui();
        model_ui::effective_selection(&ui, &selection_session)
    };
    let (session_id, request) = match job {
        ChatJob::Submit {
            session_id,
            goal,
            images,
        } => {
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
                    provider: selection.provider.clone(),
                    model: selection.model.clone(),
                    reasoning_effort: selection.effort.clone(),
                    images: if images.is_empty() {
                        None
                    } else {
                        Some(images)
                    },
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
                    provider: selection.provider.clone(),
                    model: selection.model.clone(),
                    reasoning_effort: selection.effort.clone(),

                    images: None,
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
                    provider: selection.provider.clone(),
                    model: selection.model.clone(),
                    reasoning_effort: selection.effort.clone(),

                    images: None,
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

    let run_started = Instant::now();
    let result: Result<RunResponse, RpcError> = match setup_error {
        Some(error) => Err(error),
        None => call_json(
            &shared.host,
            rpc::imports::agent_runtime::PATH,
            rpc::imports::agent_runtime::RUN,
            &request,
        ),
    };
    let elapsed_ms = run_started.elapsed().as_millis().min(u64::MAX as u128) as u64;

    let history_result = fetch_history(&shared.host, &session_id);
    let final_stream = model_ui::fetch_stream_state(shared, &session_id);
    let mut ui = shared.lock_ui();
    let chat = ui.chats.entry(session_id).or_default();
    match result {
        Ok(response) => {
            let status = run_status_str(response.status).to_string();
            let mut pending = response.pending_confirmation.map(pending_views);
            let mut last_answer = response.answer.clone();
            match history_result {
                Ok(entries) => {
                    let mut messages = derive_messages(&entries);
                    attach_image_uris(shared, &mut messages);
                    chat.messages = messages;
                    if pending.is_none() {
                        pending = Some(pending_from_entries(&entries));
                    }
                    if last_answer.is_none() {
                        last_answer = chat
                            .messages
                            .iter()
                            .rev()
                            .find(|message| {
                                message.role == "assistant" && !message.text.trim().is_empty()
                            })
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
            chat.optimistic_user = None;
            chat.last_history_poll = None;
            chat.status = status;
            chat.last_run_ms = Some(elapsed_ms);
            chat.error = response.error.map(error_view);
            chat.pending_confirmation = pending.unwrap_or_default();
            if final_stream.is_some() {
                chat.model_stream = final_stream;
            }
            if let Some(answer) = last_answer {
                chat.last_answer = Some(answer);
            } else if chat.messages.is_empty() {
                chat.last_answer = None;
            }
        }
        Err(error) => {
            chat.status = "error".into();
            chat.last_run_ms = Some(elapsed_ms);
            chat.error = Some(ChatErrorView {
                code: error.code,
                message: error.message,
                tool: None,
            });
            if final_stream.is_some() {
                chat.model_stream = final_stream;
            }
            chat.last_history_poll = None;
            if let Ok(entries) = history_result {
                let mut messages = derive_messages(&entries);
                attach_image_uris(shared, &mut messages);
                chat.messages = messages;
                chat.pending_confirmation = pending_from_entries(&entries);
                chat.initialized = true;
                chat.last_answer = chat
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == "assistant" && !message.text.trim().is_empty())
                    .map(|message| message.text.clone());
                chat.optimistic_user = None;
            } else if let Some(optimistic) = chat.optimistic_user.take() {
                // Clean up the local echo placeholder when the failed run never
                // persisted a matching user message and history is unavailable.
                if chat.messages.last() == Some(&optimistic) {
                    chat.messages.pop();
                }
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

fn tone_for_chat_status(status: &str) -> UiTone {
    match status {
        "completed" => UiTone::Success,
        "running" | "stopping" | "ready" => UiTone::Info,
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
        "stopping" => "Stopping…",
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

fn home_contribution(
    surface_id: &str,
    title: &str,
    slot: UiSlot,
    order: i32,
    chrome: UiChrome,
    root: UiNode,
) -> UiContribution {
    UiContribution {
        protocol: UI_PROTOCOL_VERSION,
        surface_id: surface_id.into(),
        title: Some(title.into()),
        window: "home".into(),
        category: None,
        chrome: Some(chrome),
        slot,
        order,
        root,
    }
}

fn settings_contribution(
    surface_id: &str,
    title: &str,
    category: &str,
    root: UiNode,
) -> UiContribution {
    UiContribution {
        protocol: UI_PROTOCOL_VERSION,
        surface_id: surface_id.into(),
        title: Some(title.into()),
        window: "settings".into(),
        category: Some(category.into()),
        chrome: Some(UiChrome::Plain),
        slot: UiSlot::Center,
        order: 20,
        root,
    }
}

fn build_sidebar_contribution(ui: &UiState, bridge_error: Option<&str>) -> UiContribution {
    home_ui::build_sidebar_contribution(ui, bridge_error)
}

fn build_chat_contribution(ui: &UiState, bridge_error: Option<&str>) -> UiContribution {
    home_ui::build_chat_contribution(ui, bridge_error)
}

fn build_agent_contribution(ui: &UiState, bridge_error: Option<&str>) -> UiContribution {
    home_ui::build_agent_contribution(ui, bridge_error)
}

fn build_all_contributions(shared: &Shared) -> Vec<(String, UiContribution)> {
    let bridge_error = shared.bridge_error_text();
    let ui = shared.lock_ui();
    let mut contributions = vec![
        (
            SIDEBAR_SURFACE_ID.into(),
            build_sidebar_contribution(&ui, bridge_error.as_deref()),
        ),
        (
            HOME_SURFACE_ID.into(),
            build_chat_contribution(&ui, bridge_error.as_deref()),
        ),
        (
            MODELS_SURFACE_ID.into(),
            home_ui::build_models_contribution(&ui, bridge_error.as_deref()),
        ),
    ];
    if BANANA_OVERLAY_ENABLED {
        contributions.push((
            AGENT_SURFACE_ID.into(),
            build_agent_contribution(&ui, bridge_error.as_deref()),
        ));
    }
    contributions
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
        map.insert(
            "model".into(),
            json!({
                "source": ui.model.source,
                "persisted": ui.model.persisted,
                "explicit_mock_test": ui.model.explicit_mock_test,
                "default_provider": ui.model.default_provider,
                "providers": ui.model.providers,
                "error": ui.model.error,
                "notice": ui.model.notice,
                "source_error": ui.model.error,
                "menu_open": ui.model.menu_open,
                "panel_open": ui.model.panel_open,
                "discovered": ui.model.discovered,
                "discovered_provider": ui.model.discovered_provider,
                "discover_error": ui.model.discover_error,
                "discover_notice": ui.model.discover_notice,
                "stream_poll_error": ui.model.last_stream_poll_error,
            }),
        );
        map.insert(
            "active_model_selection".into(),
            json!(model_ui::effective_selection(&ui, &active)),
        );
        map.insert(
            "model_selection_label".into(),
            json!(model_ui::selector_label(&ui, &active)),
        );
        map.insert(
            "dependencies".into(),
            json!({
                "gateway_available": ui.missing_dependencies.is_empty(),
                "missing": ui.missing_dependencies,
            }),
        );
        map.insert("home_surface".into(), json!(HOME_SURFACE_ID));
        map.insert("sidebar_surface".into(), json!(SIDEBAR_SURFACE_ID));
        map.insert("agent_surface".into(), json!(AGENT_SURFACE_ID));
        map.insert("surfaces".into(), json!(ALL_SURFACE_IDS));
    }
    status
}

fn run_worker(shared: Arc<Shared>, instance_token: String) {
    let mut next_init_retry = Instant::now();
    let mut next_workspace_refresh = Instant::now();
    let mut next_publish = Instant::now();
    let mut next_heartbeat = Instant::now();
    let heartbeat_deadline = Instant::now() + Duration::from_millis(1200);
    let mut any_surface_published = false;
    let mut published_this_instance: std::collections::HashSet<String> =
        std::collections::HashSet::new();

    while !shared.stop.load(Ordering::Acquire) {
        let now = Instant::now();
        model_ui::poll_streams(&shared);
        poll_live_history(&shared);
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
            // Model/tool-plugin requests are single-concurrency; polling them
            // during a live run would queue behind the run and stall the UI
            // worker (including stream updates). Refresh only while idle.
            let any_running = shared
                .lock_ui()
                .chats
                .values()
                .any(|chat| matches!(chat.status.as_str(), "running" | "stopping"));
            if !any_running {
                refresh_dependencies(&shared);
                model_ui::refresh_model_state(&shared);
            }
            next_workspace_refresh = now + WORKSPACE_REFRESH_INTERVAL;
        }

        let mut pass_attempts = 0usize;
        loop {
            let generation = shared.generation.load(Ordering::SeqCst);
            let contributions = build_all_contributions(&shared);
            let mut restart_pass = false;
            for (surface_id, contribution) in contributions {
                if Instant::now() < next_publish {
                    break;
                }
                if shared.generation.load(Ordering::SeqCst) != generation {
                    restart_pass = true;
                    break;
                }
                let already_published = published_this_instance.contains(&surface_id);
                let cache_matches = {
                    let publish = shared.lock_publish();
                    publish.published_contributions.get(&surface_id) == Some(&contribution)
                };
                if already_published && cache_matches {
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
                        any_surface_published = true;
                        published_this_instance.insert(surface_id.clone());
                        let all_published = ALL_SURFACE_IDS
                            .iter()
                            .all(|id| published_this_instance.contains(*id));
                        shared.published.store(all_published, Ordering::Release);
                        if shared.generation.load(Ordering::SeqCst) != generation {
                            // The publish may have carried a stale snapshot that
                            // overwrote an action callback update; drop the cached
                            // contribution so a fresh pass republishes it.
                            shared
                                .lock_publish()
                                .published_contributions
                                .remove(&surface_id);
                            restart_pass = true;
                            break;
                        }
                        shared
                            .lock_publish()
                            .published_contributions
                            .insert(surface_id, contribution);
                        next_heartbeat = Instant::now() + Duration::from_millis(300);
                    }
                    Err(error) => {
                        set_bridge_error(
                            &shared,
                            Some(format!("{}: {}", error.code, error.message)),
                        );
                        shared.published.store(false, Ordering::Release);
                        next_publish = Instant::now() + Duration::from_millis(500);
                        break;
                    }
                }
            }
            if !restart_pass || pass_attempts >= 4 {
                break;
            }
            pass_attempts += 1;
        }

        if !shared.action_started.load(Ordering::Acquire)
            && Instant::now() < heartbeat_deadline
            && Instant::now() >= next_heartbeat
        {
            let generation = shared.generation.load(Ordering::SeqCst);
            let cached: Vec<(String, UiContribution)> = shared
                .lock_publish()
                .published_contributions
                .iter()
                .map(|(surface_id, contribution)| (surface_id.clone(), contribution.clone()))
                .collect();
            let mut heartbeat_ok = true;
            for (surface_id, contribution) in cached {
                if shared.generation.load(Ordering::SeqCst) != generation {
                    heartbeat_ok = false;
                    break;
                }
                match publish_surface(&shared.host, &instance_token, &contribution) {
                    Ok(()) => {
                        any_surface_published = true;
                        if shared.generation.load(Ordering::SeqCst) != generation {
                            shared
                                .lock_publish()
                                .published_contributions
                                .remove(&surface_id);
                            heartbeat_ok = false;
                            break;
                        }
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
                let all_published = ALL_SURFACE_IDS
                    .iter()
                    .all(|id| published_this_instance.contains(*id));
                shared.published.store(all_published, Ordering::Release);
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

fn wait_for_initial_publish(shared: &Shared) {
    // Ensure this plugin generation has republished every surface with its
    // own instance token before handling actions. A retiring generation may
    // still be registered while the new one starts up; acting on a surface
    // still owned by the old token lets its delayed deactivate remove the
    // surface mid-action.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !shared.published.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(5));
    }
}

fn handle_ui_action(shared: &Shared, payload: &[u8]) -> Result<Vec<u8>, RpcError> {
    let request: ActionCallbackRequest = serde_json::from_slice(payload)
        .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
    shared.action_started.store(true, Ordering::Release);
    if !ALL_SURFACE_IDS.contains(&request.surface_id.as_str()) {
        return Err(RpcError::new("BAD_REQUEST", "unknown Banana surface"));
    }
    wait_for_initial_publish(shared);

    let mut draft_only = false;
    if request.action.starts_with("model.") {
        let value = model_ui::handle_action(shared, &request, &request.action)?;
        let response = ActionCallbackResponse {
            result: Some(value),
            updated: None,
        };
        return serde_json::to_vec(&response)
            .map_err(|error| RpcError::new("ENCODE", error.to_string()));
    }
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
        (_, "chat.paste_image") => {
            let target = if request.surface_id == AGENT_SURFACE_ID {
                BANANA_SINGLETON_SESSION_ID.to_string()
            } else {
                chat_target_session(shared, &request.surface_id)?
            };
            let value = request
                .value
                .as_ref()
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    RpcError::new(
                        "BAD_REQUEST",
                        "image paste requires a storage reference value",
                    )
                })?;
            let storage_path = value
                .get("storage_path")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let key = value.get("key").and_then(Value::as_str).unwrap_or_default();
            let mime = value
                .get("mime")
                .and_then(Value::as_str)
                .unwrap_or("image/png");
            let width = value
                .get("width")
                .and_then(Value::as_u64)
                .map(|value| value.min(u32::MAX as u64) as u32);
            let height = value
                .get("height")
                .and_then(Value::as_u64)
                .map(|value| value.min(u32::MAX as u64) as u32);
            if mime != "image/png"
                || key.is_empty()
                || key.len() > 96
                || !key
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
                || storage_path != IMAGE_STORAGE_PATH
            {
                return Err(RpcError::new(
                    "BAD_REQUEST",
                    "unsupported image paste reference",
                ));
            }
            let bytes = shared.storage_get_image(key).ok_or_else(|| {
                RpcError::new(
                    "BAD_REQUEST",
                    "pasted image was not found in /common/storage (PNG <= 96 KiB required)",
                )
            })?;
            // Mirror the PNG into the model plugin's storage mount so provider
            // requests can resolve bytes without base64 entering ChatMessage.
            shared.store_model_image(key, &bytes).map_err(|error| {
                RpcError::new(
                    "MODEL_ERROR",
                    format!("image attachment storage is unavailable: {error}"),
                )
            })?;
            let data_uri = clevis_ui::png_data_uri(&bytes);
            let pending_count = {
                let mut ui = shared.lock_ui();
                let chat = ui.chats.entry(target).or_default();
                if !chat.pending_images.iter().any(|image| image.key == key) {
                    if chat.pending_images.len() >= 8 {
                        return Err(RpcError::new(
                            "BAD_REQUEST",
                            "at most 8 images can be attached to one message",
                        ));
                    }
                    chat.pending_images.push(PendingImageView {
                        key: key.to_string(),
                        mime: "image/png".into(),
                        width,
                        height,
                        data_uri,
                    });
                }
                chat.pending_images.len()
            };
            json!({"ok": true, "key": key, "pending_images": pending_count})
        }
        (_, "chat.remove_image") => {
            let target = if request.surface_id == AGENT_SURFACE_ID {
                BANANA_SINGLETON_SESSION_ID.to_string()
            } else {
                chat_target_session(shared, &request.surface_id)?
            };
            let index = request
                .payload
                .as_ref()
                .or(request.value.as_ref())
                .and_then(|payload| payload.get("index"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let pending_count = {
                let mut ui = shared.lock_ui();
                let chat = ui.chats.entry(target).or_default();
                if index < chat.pending_images.len() {
                    chat.pending_images.remove(index);
                }
                chat.pending_images.len()
            };
            json!({"ok": true, "pending_images": pending_count})
        }
        (_, "chat.send") | (_, "agent.send") => {
            let is_agent = request.action == "agent.send";
            let target = if is_agent {
                BANANA_SINGLETON_SESSION_ID.to_string()
            } else {
                chat_target_session(shared, &request.surface_id)?
            };
            let pending_images = {
                let ui = shared.lock_ui();
                ui.chats
                    .get(&target)
                    .map(|chat| chat.pending_images.clone())
                    .unwrap_or_default()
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
            if text.is_empty() && pending_images.is_empty() {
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
            if let Some(error) = model_ui::check_model_ready(shared, &target) {
                let mut ui = shared.lock_ui();
                let chat = ui.chats.entry(target.clone()).or_default();
                chat.status = "error".into();
                chat.error = Some(error.clone());
                chat.model_stream = None;
                let response = ActionCallbackResponse {
                    result: Some(json!({
                        "submitted": false,
                        "error": error,
                    })),
                    updated: None,
                };
                return serde_json::to_vec(&response)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()));
            }
            if let Some(error) = model_ui::check_images_ready(shared, &target) {
                let mut ui = shared.lock_ui();
                let chat = ui.chats.entry(target.clone()).or_default();
                chat.status = "error".into();
                chat.error = Some(error.clone());
                chat.model_stream = None;
                let response = ActionCallbackResponse {
                    result: Some(json!({
                        "submitted": false,
                        "error": error,
                    })),
                    updated: None,
                };
                return serde_json::to_vec(&response)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()));
            }
            let context_images: Vec<agent_contracts::ContextImage> = pending_images
                .iter()
                .map(|image| agent_contracts::ContextImage {
                    key: image.key.clone(),
                    mime: image.mime.clone(),
                    width: image.width,
                    height: image.height,
                })
                .collect();
            // Local echo: show the user's message (and its image thumbnails)
            // immediately instead of waiting for the synchronous runtime run to
            // finish and rewrite chat.messages from /agent/context history.
            let optimistic = ChatMessageView {
                role: "user".into(),
                text: truncate_bytes(&text, MAX_STORED_MESSAGE_BYTES),
                images: pending_images
                    .iter()
                    .map(|image| ChatImageView {
                        key: image.key.clone(),
                        mime: image.mime.clone(),
                        width: image.width,
                        height: image.height,
                        data_uri: Some(image.data_uri.clone()),
                    })
                    .collect(),
                reasoning: String::new(),
                tool_calls: Vec::new(),
            };
            {
                let mut ui = shared.lock_ui();
                let chat = ui.chats.entry(target.clone()).or_default();
                chat.status = "running".into();
                chat.error = None;
                chat.model_stream = None;
                chat.pending_confirmation.clear();
                chat.input_clear_toggle = !chat.input_clear_toggle;
                chat.draft.clear();
                chat.pending_images.clear();
                chat.messages.push(optimistic.clone());
                chat.optimistic_user = Some(optimistic.clone());
                chat.last_history_poll = None;
            }
            if let Err(error) = shared.queue_job(ChatJob::Submit {
                session_id: target.clone(),
                goal: text,
                images: context_images,
            }) {
                let mut ui = shared.lock_ui();
                let chat = ui.chats.entry(target).or_default();
                chat.status = "error".into();
                chat.error = Some(ChatErrorView {
                    code: error.code.clone(),
                    message: error.message.clone(),
                    tool: None,
                });
                chat.optimistic_user = None;
                if chat.messages.last() == Some(&optimistic) {
                    chat.messages.pop();
                }
                return Err(error);
            }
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
                chat.last_history_poll = None;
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
                chat.last_history_poll = None;
            }
            shared.queue_job(ChatJob::Cancel { session_id: target })?;
            json!({"cancelling": true})
        }
        (_, "chat.stop") | (_, "agent.stop") => {
            let target = if request.action == "agent.stop" {
                BANANA_SINGLETON_SESSION_ID.to_string()
            } else {
                chat_target_session(shared, &request.surface_id)?
            };
            let payload = serde_json::to_vec(&json!({"session_id": target}))
                .map_err(|error| RpcError::new("ENCODE", error.to_string()))?;
            let reply = shared.host.invoke(
                rpc::imports::agent_runtime::PATH,
                rpc::imports::agent_runtime::CANCEL,
                payload,
            )?;
            let cancelled = serde_json::from_slice::<Value>(&reply)
                .ok()
                .and_then(|value| value.get("cancelled").and_then(Value::as_bool))
                .unwrap_or(false);
            if cancelled {
                let mut ui = shared.lock_ui();
                if let Some(chat) = ui.chats.get_mut(&target) {
                    if chat.status == "running" {
                        chat.status = "stopping".into();
                    }
                }
            }
            json!({"stopping": cancelled})
        }
        (_, "session.banana") => {
            // While the floating banana overlay is hidden, the sidebar entry
            // opens the Super Banana direct chat in the main conversation
            // column (banana-singleton) instead of toggling the overlay.
            ensure_singleton(&shared.host)?;
            ensure_chat_initialized(shared, BANANA_SINGLETON_SESSION_ID)?;
            let mut ui = shared.lock_ui();
            if ui.active_session_id != BANANA_SINGLETON_SESSION_ID {
                ui.active_session_id = BANANA_SINGLETON_SESSION_ID.to_string();
                let chat = ui
                    .chats
                    .entry(BANANA_SINGLETON_SESSION_ID.to_string())
                    .or_default();
                chat.input_clear_toggle = !chat.input_clear_toggle;
                chat.draft.clear();
            }
            json!({
                "session_id": BANANA_SINGLETON_SESSION_ID,
                "active_session_id": BANANA_SINGLETON_SESSION_ID,
                "focused": true
            })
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
        (_, "chat.new") => {
            let workspace_id = {
                let ui = shared.lock_ui();
                let active = ui.active_session_id.clone();
                ui.sessions
                    .iter()
                    .find(|session| session.id == active)
                    .and_then(|session| session.workspace_id.clone())
                    .or_else(|| ui.workspaces.first().map(|workspace| workspace.id.clone()))
            };
            let Some(workspace_id) = workspace_id else {
                return Err(RpcError::new(
                    "BAD_REQUEST",
                    "no workspace available to create a chat",
                ));
            };
            let session_id = create_session(shared, &workspace_id)?;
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
    shared.generation.fetch_add(1, Ordering::SeqCst);

    let built = build_all_contributions(shared);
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
            image_uris: Mutex::new(HashMap::new()),
            publish: Mutex::new(PublishState::default()),
            action_started: AtomicBool::new(false),
            generation: AtomicU64::new(0),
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
            reasoning: None,
            duration_ms: None,
            images: None,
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
                        images: Vec::new(),
                        reasoning: String::new(),
                        tool_calls: Vec::new(),
                    },
                    ChatMessageView {
                        role: "assistant".into(),
                        text: "mock: completed".into(),
                        images: Vec::new(),
                        reasoning: String::new(),
                        tool_calls: Vec::new(),
                    },
                ],
                status: "completed".into(),
                last_run_ms: Some(1200),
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
                    images: Vec::new(),
                    reasoning: String::new(),
                    tool_calls: Vec::new(),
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
                UiNode::Select { label, detail, .. } => Some(format!(
                    "{} {}",
                    label,
                    detail.as_deref().unwrap_or_default()
                )),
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
                UiNode::Badge { text, .. } => Some(text.clone()),
                UiNode::IconButton { label, .. } => Some(label.clone()),
                UiNode::ListRow {
                    title,
                    subtitle,
                    trailing,
                    ..
                } => Some(format!(
                    "{} {} {}",
                    title,
                    subtitle.as_deref().unwrap_or_default(),
                    trailing.as_deref().unwrap_or_default()
                )),
                UiNode::SectionHeader {
                    title, trailing, ..
                } => Some(format!(
                    "{} {}",
                    title,
                    trailing.as_deref().unwrap_or_default()
                )),
                UiNode::Card {
                    title, subtitle, ..
                } => Some(format!(
                    "{} {}",
                    title.as_deref().unwrap_or_default(),
                    subtitle.as_deref().unwrap_or_default()
                )),
                UiNode::ToolCallCard { name, summary, .. } => Some(format!("{name} {summary}")),
                UiNode::EmptyState {
                    title,
                    description,
                    action_label,
                    ..
                } => Some(format!(
                    "{} {} {}",
                    title,
                    description.as_deref().unwrap_or_default(),
                    action_label.as_deref().unwrap_or_default()
                )),
                UiNode::Composer { model, hint, .. } => Some(format!(
                    "{} {}",
                    model.as_deref().unwrap_or_default(),
                    hint.as_deref().unwrap_or_default()
                )),
                UiNode::Tabs { tabs, .. } => Some(
                    tabs.iter()
                        .map(|tab| tab.label.clone())
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                UiNode::Avatar { initials, .. } => initials.clone(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase()
    }

    #[test]
    fn banana_overlay_surface_is_hidden_this_round() {
        assert!(!BANANA_OVERLAY_ENABLED);
        assert_eq!(
            ALL_SURFACE_IDS,
            [SIDEBAR_SURFACE_ID, HOME_SURFACE_ID, MODELS_SURFACE_ID]
        );
        assert!(!ALL_SURFACE_IDS.contains(&AGENT_SURFACE_ID));
    }

    #[test]
    fn sidebar_lists_projects_and_banana_direct_chat_without_pet_labels() {
        let ui = sample_ui();
        let sidebar = build_sidebar_contribution(&ui, None);
        clevis_ui::validate_contribution(&sidebar).unwrap();
        assert_eq!(sidebar.surface_id, SIDEBAR_SURFACE_ID);
        assert_eq!(sidebar.slot, UiSlot::Left);
        assert_eq!(sidebar.chrome, Some(UiChrome::Bleed));
        assert!(matches!(
            sidebar.root,
            UiNode::Pane {
                grow: true,
                padding_bottom: Some(84),
                ..
            }
        ));
        let rendered = serde_json::to_string(&sidebar).unwrap();
        for needle in [
            "Super Banana",
            "Banana chat",
            "Direct Super Banana session",
            "Demo Project",
            "Release checklist",
            "data:image/png;base64,",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
        assert!(find_node(&sidebar, "banana.sidebar.ws.0.path").is_none());
        assert!(!rendered.contains("/tmp/demo"));
        // The hidden overlay must not leave stale drag/floating guidance.
        for stale in [
            "Drag the banana",
            "Esc closes",
            "Floating chat",
            "Full Clevis control",
        ] {
            assert!(
                !rendered.contains(stale),
                "stale sidebar copy present: {stale}"
            );
        }
        assert!(find_node(&sidebar, "banana.sidebar.footer").is_none());
        assert!(find_node(&sidebar, "banana.sidebar.banana.error").is_none());
        // The shell's gear orb is the only settings entry; the Banana sidebar
        // no longer duplicates a Settings row or its subtitle.
        assert!(find_node(&sidebar, "banana.sidebar.settings").is_none());
        assert!(find_node(&sidebar, "shell.settings.orb").is_none());
        assert!(!rendered.contains("Appearance, grants and plugins"));
        let UiNode::ListItem { action, .. } = find_node(&sidebar, "banana.sidebar.banana").unwrap()
        else {
            panic!("banana entry");
        };
        assert_eq!(action, "session.banana");
        assert!(matches!(
            find_node(&sidebar, "banana.sidebar.projects.header").unwrap(),
            UiNode::SectionHeader { .. }
        ));
        assert!(matches!(
            find_node(&sidebar, "banana.sidebar.ws.0.new").unwrap(),
            UiNode::IconButton {
                action,
                shape: clevis_ui::UiButtonShape::Rounded,
                ..
            } if action == "session.new"
        ));
        // The project list scrolls while Settings and the footer stay pinned
        // outside the scroll above the bottom keep-out for the Settings orb.
        let UiNode::Scroll {
            grow: true,
            axis,
            children,
            ..
        } = find_node(&sidebar, "banana.sidebar.scroll").unwrap()
        else {
            panic!("sidebar scroll");
        };
        assert_eq!(*axis, clevis_ui::UiScrollAxis::Vertical);
        let scroll_json = serde_json::to_string(children).unwrap();
        assert!(scroll_json.contains("banana.sidebar.ws.0.session.0"));
        assert!(!scroll_json.contains("banana.sidebar.settings"));
        assert!(!scroll_json.contains("banana.sidebar.footer"));
        let visible = visible_text(&sidebar);
        assert!(!visible.contains("pet"));
        assert!(!visible.contains("mascot"));
        assert!(!visible.contains("clicks"));
        assert!(!visible.contains("drag the banana"));
        assert!(!visible.contains("floating"));
    }

    #[test]
    fn banana_direct_chat_is_served_in_the_main_conversation_column() {
        let mut ui = sample_ui();
        ui.active_session_id = BANANA_SINGLETON_SESSION_ID.into();
        let banana_chat = ui.chats.get_mut(BANANA_SINGLETON_SESSION_ID).unwrap();
        banana_chat.messages.clear();
        banana_chat.status = "ready".into();
        let chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&chat).unwrap();
        assert_eq!(chat.slot, UiSlot::Center);
        let rendered = serde_json::to_string(&chat).unwrap();
        for needle in [
            "Super Banana",
            "Direct session · full Clevis control",
            "Full Clevis control",
            "Ask Super Banana to operate Clevis",
            "banana.composer",
            "banana.input",
            "banana.send",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
        assert!(!rendered.contains("floating banana"));
        let UiNode::Text { text, .. } = find_node(&chat, "banana.chat.title").unwrap() else {
            panic!("chat title");
        };
        assert_eq!(text, "Super Banana");
        assert!(find_node(&chat, "banana.chat.preset").is_none());
        assert!(find_node(&chat, "banana.chat.status").is_none());
        assert!(find_node(&chat, "banana.chat.new_session").is_none());
        let UiNode::Badge { text, .. } = find_node(&chat, "banana.chat.scope").unwrap() else {
            panic!("chat scope badge");
        };
        assert_eq!(text, "Full Clevis control");
    }

    #[test]
    fn home_center_is_project_session_chat_with_codex_composer() {
        let ui = sample_ui();
        let chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&chat).unwrap();
        assert_eq!(chat.surface_id, HOME_SURFACE_ID);
        assert_eq!(chat.slot, UiSlot::Center);
        assert_eq!(chat.chrome, Some(UiChrome::Bleed));
        assert!(matches!(
            chat.root,
            UiNode::Pane {
                grow: true,
                padding_bottom: Some(20),
                ..
            }
        ));
        let rendered = serde_json::to_string(&chat).unwrap();
        for needle in [
            "Release checklist",
            "Project session",
            "banana.messages",
            "banana.input",
            "banana.send",
            "banana.model.selector",
            "banana.chat.disclaimer",
            "问任何问题",
            "hello normal",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
        assert!(find_node(&chat, "banana.chat.preset").is_none());
        assert!(find_node(&chat, "banana.chat.status").is_none());
        assert!(find_node(&chat, "banana.chat.new_session").is_none());
        let sidebar = build_sidebar_contribution(&ui, None);
        assert!(find_node(&sidebar, "banana.sidebar.ws.0.new").is_some());
        assert!(!rendered.contains("banana.composer.attach"));
        assert!(!rendered.contains("banana.composer.plus"));
        assert!(!rendered.contains("Paperclip"));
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
        let UiNode::Composer { model, hint, .. } = find_node(&chat, "banana.composer").unwrap()
        else {
            panic!("composer");
        };
        // The model selector and status controls live inside the composer
        // toolbar now; the legacy footer pill/hint are gone.
        assert!(model.is_none());
        assert!(hint.is_none());
        assert!(find_node(&chat, "banana.composer.toolbar").is_some());
        let UiNode::Select {
            action,
            label,
            detail,
            max_width,
            ..
        } = find_node(&chat, "banana.model.selector").unwrap()
        else {
            panic!("model selector");
        };
        assert_eq!(action, "model.menu.toggle");
        assert_eq!(label, "模型未配置");
        assert!(detail.is_none());
        assert_eq!(*max_width, Some(280));
        assert!(find_node(&chat, "banana.chat.disclaimer").is_some());
        let UiNode::IconButton {
            icon,
            shape,
            action,
            payload,
            ..
        } = find_node(&chat, "banana.send").unwrap()
        else {
            panic!("send button");
        };
        assert_eq!(*icon, clevis_ui::UiIcon::Send);
        assert_eq!(*shape, clevis_ui::UiButtonShape::Circle);
        assert_eq!(action, "chat.send");
        assert_eq!(payload, &Some(json!({"submit": "button"})));
        assert!(find_node(&chat, "banana.chat.status_line").is_some());
        // The message scroll grows to fill the column so the composer (and
        // the telemetry/disclaimer line directly under it) stay pinned to the
        // bottom of the window.
        let chat_children = chat.root.children();
        assert_eq!(
            chat_children.last().unwrap().id(),
            "banana.model.status_line",
            "status/disclaimer line sits directly under the bottom-pinned composer"
        );
        assert_eq!(
            chat_children[chat_children.len() - 2].id(),
            "banana.composer",
            "composer must be pinned directly above the status line"
        );
        assert!(!rendered.contains("UI tools only"));
        assert!(!rendered.contains("0 messages"));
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
        let UiNode::Composer { model, hint, .. } =
            find_node(&agent, "banana.agent.composer").unwrap()
        else {
            panic!("agent composer");
        };
        assert_eq!(model.as_deref(), Some("Super Banana"));
        assert_eq!(hint.as_deref(), Some("Enter to send · Esc to close"));
        let UiNode::IconButton {
            icon,
            shape,
            action,
            payload,
            ..
        } = find_node(&agent, "banana.agent.send").unwrap()
        else {
            panic!("agent send");
        };
        assert_eq!(*icon, clevis_ui::UiIcon::Send);
        assert_eq!(*shape, clevis_ui::UiButtonShape::Circle);
        assert_eq!(action, "agent.send");
        assert_eq!(payload, &Some(json!({"submit": "button"})));
        let UiNode::IconButton {
            action: close_action,
            ..
        } = find_node(&agent, "banana.agent.close").unwrap()
        else {
            panic!("agent close");
        };
        assert_eq!(close_action, "agent.collapse");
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
    fn completed_chat_status_line_reports_elapsed_time() {
        let mut ui = sample_ui();
        let chat_state = ui.chats.get_mut("ws-demo-s1").unwrap();
        chat_state.status = "completed".into();
        chat_state.last_run_ms = Some(1200);
        let chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&chat).unwrap();
        let UiNode::Text { text, .. } = find_node(&chat, "banana.chat.status_text").unwrap() else {
            panic!("status text");
        };
        assert_eq!(text, "Worked for 1.2s");
    }

    #[test]
    fn history_derivation_keeps_reasoning_and_tool_trajectory_and_detects_pending_calls() {
        let mut user = entry(ContextRole::User, "hello");
        user.sequence = 1;
        let mut assistant_calls = entry(ContextRole::Assistant, "");
        assistant_calls.sequence = 2;
        assistant_calls.reasoning = Some("think before calling tools".into());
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
        tool.duration_ms = Some(42);
        let entries = vec![user.clone(), assistant_calls.clone(), tool.clone()];
        let messages = derive_messages(&entries);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].text, "hello");
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[1].text, "");
        assert_eq!(messages[1].reasoning, "think before calling tools");
        assert_eq!(messages[1].tool_calls.len(), 2);
        assert_eq!(messages[1].tool_calls[0].name, "list");
        assert_eq!(messages[1].tool_calls[0].status, "completed");
        assert_eq!(messages[1].tool_calls[0].duration_ms, Some(42));
        assert_eq!(
            messages[1].tool_calls[0].result.as_deref(),
            Some("{\"ok\":true}")
        );
        assert_eq!(messages[1].tool_calls[1].name, "type");
        assert_eq!(messages[1].tool_calls[1].status, "pending");
        assert!(messages[1].tool_calls[1].result.is_none());
        let pending = pending_from_entries(&entries);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "call_2");
        assert_eq!(pending[0].name, "type");

        let mut final_assistant = entry(ContextRole::Assistant, "done");
        final_assistant.sequence = 4;
        final_assistant.reasoning = Some("final reasoning".into());
        let messages = derive_messages(&[user, assistant_calls, tool, final_assistant]);
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[2].role, "assistant");
        assert_eq!(messages[2].text, "done");
        assert_eq!(messages[2].reasoning, "final reasoning");
        assert!(messages[2].tool_calls.is_empty());

        // Orphan tool results are surfaced as a tool card, never swallowed.
        let mut orphan = entry(ContextRole::Tool, "{\"ok\":false}");
        orphan.tool_call_id = Some("missing_call".into());
        orphan.name = Some("click".into());
        orphan.is_error = Some(true);
        orphan.duration_ms = Some(7);
        let orphan_messages = derive_messages(&[orphan]);
        assert_eq!(orphan_messages.len(), 1);
        assert_eq!(orphan_messages[0].role, "tool");
        assert_eq!(orphan_messages[0].tool_calls.len(), 1);
        assert_eq!(orphan_messages[0].tool_calls[0].name, "click");
        assert_eq!(orphan_messages[0].tool_calls[0].status, "error");
        assert_eq!(orphan_messages[0].tool_calls[0].duration_ms, Some(7));

        let mut all_done = entries.clone();
        let mut second_tool = entry(ContextRole::Tool, "{\"ok\":true}");
        second_tool.tool_call_id = Some("call_2".into());
        all_done.push(second_tool);
        assert!(pending_from_entries(&all_done).is_empty());
    }

    #[test]
    fn optimistic_user_message_dedupes_against_live_context_history() {
        let optimistic = ChatMessageView {
            role: "user".into(),
            text: "hello now".into(),
            images: vec![ChatImageView {
                key: "img-1.png".into(),
                mime: "image/png".into(),
                width: Some(64),
                height: Some(32),
                data_uri: Some(clevis_ui::png_data_uri(BANANA_PNG)),
            }],
            reasoning: String::new(),
            tool_calls: Vec::new(),
        };
        let mut chat = ChatState {
            status: "running".into(),
            messages: vec![optimistic.clone()],
            optimistic_user: Some(optimistic.clone()),
            ..ChatState::default()
        };
        apply_live_messages(&mut chat, Vec::new());
        assert_eq!(chat.messages, vec![optimistic.clone()]);
        assert_eq!(chat.optimistic_user, Some(optimistic.clone()));
        let committed = vec![ChatMessageView {
            role: "user".into(),
            text: "hello now".into(),
            images: vec![ChatImageView {
                key: "img-1.png".into(),
                mime: "image/png".into(),
                width: Some(64),
                height: Some(32),
                data_uri: None,
            }],
            reasoning: String::new(),
            tool_calls: Vec::new(),
        }];
        apply_live_messages(&mut chat, committed.clone());
        assert_eq!(chat.messages, committed);
        assert!(chat.optimistic_user.is_none());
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
            images: Vec::new(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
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

    #[test]
    fn chat_surface_renders_streaming_bubble_selector_and_error_feedback() {
        let mut ui = sample_ui();
        ui.model.loaded = true;
        ui.model.source = "storage".into();
        ui.model.persisted = true;
        ui.model.default_provider = Some("magpie".into());
        ui.model.providers = vec![model_ui::ModelProviderView {
            name: "magpie".into(),
            kind: "openai_chat_completions".into(),
            base_url: Some("http://127.0.0.1:3425/v1".into()),
            model: Some("deepseek-v4.1-flash-free".into()),
            has_api_key: true,
            api_key_source: Some("config".into()),
            default: true,
            allow_mock_test: false,
        }];
        ui.model.config_doc = json!({
            "default": "magpie",
            "providers": {
                "magpie": {
                    "kind": "openai_chat_completions",
                    "model": "deepseek-v4.1-flash-free",
                    "defaults": {"reasoning": {"effort": "max"}}
                }
            }
        });
        assert_eq!(
            model_ui::selector_label(&ui, "ws-demo-s1"),
            "magpie/deepseek-v4.1-flash-free · max"
        );
        {
            let chat = ui.chats.get_mut("ws-demo-s1").unwrap();
            chat.status = "running".into();
            chat.model_stream = Some(model_ui::ModelStreamView {
                phase: "streaming".into(),
                provider: "magpie".into(),
                model: "deepseek-v4.1-flash-free".into(),
                effort: Some("max".into()),
                text: "partial real answer".into(),
                ttft_ms: Some(420),
                tokens_per_second: Some(120.0),
                total_tokens: Some(200),
                cache_hit_percent: Some(50.0),
                ..model_ui::ModelStreamView::default()
            });
        }
        let streaming = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&streaming).unwrap();
        let UiNode::Pane {
            children, padding, ..
        } = find_node(&streaming, "banana.chat.streaming").unwrap()
        else {
            panic!("streaming reply");
        };
        assert_eq!(*padding, Some(12));
        assert_eq!(
            visible_text(&streaming),
            visible_text(&streaming).to_lowercase(),
            "visible text helper lowercases"
        );
        assert!(children.iter().any(
            |child| matches!(child, UiNode::Markdown { text, .. } if text == "partial real answer")
        ));
        let UiNode::Select { label, detail, .. } =
            find_node(&streaming, "banana.model.selector").unwrap()
        else {
            panic!("model selector");
        };
        assert_eq!(label, "magpie/deepseek-v4.1-flash-free");
        assert_eq!(detail.as_deref(), Some("max"));
        assert!(matches!(
            find_node(&streaming, "banana.chat.message.1").unwrap(),
            UiNode::Card { .. }
        ));
        assert!(find_node(&streaming, "banana.chat.status_spinner").is_some());
        assert!(find_node(&streaming, "banana.chat.status_icon").is_none());
        assert!(find_node(&streaming, "banana.model.ttft").is_some());
        assert!(find_node(&streaming, "banana.model.speed").is_some());
        assert!(find_node(&streaming, "banana.model.tokens").is_some());
        assert!(find_node(&streaming, "banana.model.cache").is_some());
        let UiNode::IconButton { action, icon, .. } = find_node(&streaming, "banana.send").unwrap()
        else {
            panic!("running send button");
        };
        assert_eq!(action, "chat.stop");
        assert_eq!(*icon, clevis_ui::UiIcon::Close);

        {
            let chat = ui.chats.get_mut("ws-demo-s1").unwrap();
            chat.status = "error".into();
            chat.model_stream = None;
            chat.error = Some(ChatErrorView {
                code: "MODEL_ERROR".into(),
                message: "missing credential".into(),
                tool: None,
            });
        }
        let failed = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&failed).unwrap();
        let UiNode::Text { text, .. } = find_node(&failed, "banana.chat.error").unwrap() else {
            panic!("error panel text");
        };
        assert!(text.contains("MODEL_ERROR"));
        assert!(text.contains("missing credential"));
        assert!(find_node(&failed, "banana.chat.streaming").is_none());
        assert!(find_node(&failed, "banana.chat.status_spinner").is_none());
        assert!(find_node(&failed, "banana.chat.status_icon").is_some());
    }

    #[test]
    fn assistant_reply_is_flat_without_card_and_keeps_markdown_and_images() {
        let mut ui = sample_ui();
        let data_uri = clevis_ui::png_data_uri(BANANA_PNG);
        let chat_state = ui.chats.get_mut("ws-demo-s1").unwrap();
        chat_state.messages.push(ChatMessageView {
            role: "assistant".into(),
            text: "# Plan\n\n- **bold** item".into(),
            images: vec![ChatImageView {
                key: "img-1.png".into(),
                mime: "image/png".into(),
                width: Some(64),
                height: Some(32),
                data_uri: Some(data_uri),
            }],
            reasoning: String::new(),
            tool_calls: Vec::new(),
        });
        let chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&chat).unwrap();
        assert!(matches!(
            find_node(&chat, "banana.chat.message.1").unwrap(),
            UiNode::Card { .. }
        ));
        assert!(matches!(
            find_node(&chat, "banana.chat.message.2").unwrap(),
            UiNode::Pane {
                padding: Some(12),
                ..
            }
        ));
        let UiNode::Markdown { text, .. } =
            find_node(&chat, "banana.chat.message.2.markdown").unwrap()
        else {
            panic!("assistant markdown");
        };
        assert!(text.contains("**bold**"));
        let UiNode::Image { src, .. } = find_node(&chat, "banana.chat.message.2.image.0").unwrap()
        else {
            panic!("assistant image");
        };
        assert!(src.starts_with("data:image/png;base64,"));
    }

    #[test]
    fn model_panel_and_menu_are_built_with_only_real_controls() {
        let mut ui = sample_ui();
        ui.model.loaded = true;
        ui.model.default_provider = Some("magpie".into());
        ui.model.providers = vec![model_ui::ModelProviderView {
            name: "magpie".into(),
            kind: "openai_chat_completions".into(),
            base_url: Some("http://127.0.0.1:3425/v1".into()),
            model: Some("model-a".into()),
            has_api_key: true,
            api_key_source: Some("env:LOCAL_KEY".into()),
            default: true,
            allow_mock_test: false,
        }];
        ui.model.config_doc = json!({
            "default": "magpie",
            "providers": {
                "magpie": {
                    "kind": "openai_chat_completions",
                    "base_url": "http://127.0.0.1:3425/v1",
                    "api_key_env": "LOCAL_KEY",
                    "model": "model-a",
                    "headers": {"X-Test": "1"}
                }
            }
        });
        ui.model.menu_open = true;
        let menu_chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&menu_chat).unwrap();
        assert!(find_node(&menu_chat, "banana.model.menu").is_some());
        let UiNode::Select {
            action,
            label,
            detail,
            ..
        } = find_node(&menu_chat, "banana.model.selector").unwrap()
        else {
            panic!("selector");
        };
        assert_eq!(action, "model.menu.toggle");
        assert_eq!(label, "magpie/model-a");
        assert!(detail.is_none());
        let UiNode::Button {
            action: settings_action,
            payload: settings_payload,
            ..
        } = find_node(&menu_chat, "banana.model.menu.open_settings").unwrap()
        else {
            panic!("models settings entry");
        };
        assert_eq!(settings_action, "shell.settings.open");
        assert_eq!(settings_payload, &Some(json!({"category": "models"})));
        assert!(find_node(&menu_chat, "banana.model.panel.open").is_none());
        assert!(find_node(&menu_chat, "banana.model.composer.attach").is_none());
        let rendered = serde_json::to_string(&menu_chat).unwrap();
        assert!(!rendered.contains("Paperclip"));
        assert!(!rendered.contains("microphone"));
        assert!(!rendered.contains("banana.composer.attach"));
    }
    fn ui_with_discovered() -> UiState {
        let mut ui = sample_ui();
        ui.model.loaded = true;
        ui.model.default_provider = Some("magpie".into());
        ui.model.discovered_provider = Some("magpie".into());
        ui.model.providers = vec![model_ui::ModelProviderView {
            name: "magpie".into(),
            kind: "openai_chat_completions".into(),
            base_url: Some("http://127.0.0.1:3425/v1".into()),
            model: Some("alpha".into()),
            has_api_key: true,
            api_key_source: Some("env:LOCAL_KEY".into()),
            default: true,
            allow_mock_test: false,
        }];
        ui.model.config_doc = json!({
            "default": "magpie",
            "providers": {
                "magpie": {
                    "kind": "openai_chat_completions",
                    "base_url": "http://127.0.0.1:3425/v1",
                    "model": "alpha",
                    "default_effort": "medium",
                    "redaction_enabled": true,
                    "egress": {"enabled": true}
                }
            }
        });
        ui.model.editing = Some("magpie".into());
        ui.model.draft = model_ui::ModelDraft {
            name: "magpie".into(),
            kind: "openai_chat_completions".into(),
            base_url: "http://127.0.0.1:3425/v1".into(),
            api_key_env: "LOCAL_KEY".into(),
            model: "alpha".into(),
            headers_json: String::new(),
            effort: "medium".into(),
            api_key: None,
        };
        ui.model.discovered = vec![
            model_ui::ModelDiscoveredView {
                id: "alpha".into(),
                display_name: Some("Alpha Vision".into()),
                efforts: vec!["low".into(), "medium".into()],
                reasoning_supported: Some(true),
                vision: Some(true),
            },
            model_ui::ModelDiscoveredView {
                id: "beta".into(),
                display_name: None,
                efforts: Vec::new(),
                reasoning_supported: Some(false),
                vision: Some(false),
            },
        ];
        ui
    }

    #[test]
    fn models_surface_is_a_real_settings_category_with_configuration_controls() {
        let ui = ui_with_discovered();
        let contribution = home_ui::build_models_contribution(&ui, None);
        assert_eq!(contribution.window, "settings");
        assert_eq!(contribution.category.as_deref(), Some("models"));
        assert_eq!(contribution.surface_id, MODELS_SURFACE_ID);
        clevis_ui::validate_contribution(&contribution).unwrap();
        for id in [
            "banana.model.config_panel",
            "banana.model.field.name",
            "banana.model.field.base_url",
            "banana.model.field.api_key_env",
            "banana.model.field.api_key",
            "banana.model.field.model",
            "banana.model.field.headers",
            "banana.model.discover",
            "banana.model.test",
            "banana.model.redaction",
            "banana.model.delete",
            "banana.model.save",
            "banana.model.default_route",
        ] {
            assert!(find_node(&contribution, id).is_some(), "missing {id}");
        }
        let UiNode::Button { label, .. } =
            find_node(&contribution, "banana.model.redaction").unwrap()
        else {
            panic!("redaction toggle");
        };
        assert!(label.contains("Outbound redaction: On"), "{label}");
        let UiNode::Button {
            action, payload, ..
        } = find_node(&contribution, "banana.model.test").unwrap()
        else {
            panic!("test button");
        };
        assert_eq!(action, "model.test");
        assert_eq!(
            payload,
            &Some(json!({"provider": "magpie", "model": "alpha"}))
        );
        let text = visible_text(&contribution);
        assert!(
            text.contains("default route: magpie · alpha · medium"),
            "{text}"
        );
        assert!(ALL_SURFACE_IDS.contains(&MODELS_SURFACE_ID));
    }

    #[test]
    fn model_selector_is_two_level_with_groups_search_tags_and_real_efforts() {
        let mut ui = ui_with_discovered();
        ui.model.menu_open = true;
        let chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&chat).unwrap();
        assert!(find_node(&chat, "banana.model.menu.search_input").is_some());
        assert!(find_node(&chat, "banana.model.menu.group.0.header").is_some());
        let UiNode::Button {
            action, payload, ..
        } = find_node(&chat, "banana.model.menu.group.0.model.0").unwrap()
        else {
            panic!("model row");
        };
        assert_eq!(action, "model.menu.pick_model");
        assert_eq!(
            payload,
            &Some(json!({"provider": "magpie", "model": "alpha"}))
        );
        assert!(find_node(&chat, "banana.model.menu.group.0.model.0.effort_tag").is_some());
        assert!(find_node(&chat, "banana.model.menu.group.0.model.0.vision_tag").is_some());
        assert!(find_node(&chat, "banana.model.menu.group.0.model.0.info").is_some());
        assert!(find_node(&chat, "banana.model.menu.group.0.model.1.vision_tag").is_some());
        ui.model.menu_search = "beta".into();
        let filtered = build_chat_contribution(&ui, None);
        assert!(find_node(&filtered, "banana.model.menu.group.0.model.0").is_some());
        assert!(find_node(&filtered, "banana.model.menu.group.0.model.1").is_none());
        ui.model.menu_search.clear();

        ui.model.menu_effort_model = Some("alpha".into());
        ui.model_selections.insert(
            "ws-demo-s1".into(),
            model_ui::ModelSelectionView {
                provider: Some("magpie".into()),
                model: Some("alpha".into()),
                effort: Some("medium".into()),
            },
        );
        let efforts = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&efforts).unwrap();
        let mut labels = Vec::new();
        for node in walk(&efforts.root) {
            if let UiNode::Button { action, label, .. } = node {
                if action == "model.select_effort" {
                    labels.push(label.clone());
                }
            }
        }
        assert!(labels.contains(&"low".to_string()), "{labels:?}");
        assert!(labels.contains(&"medium".to_string()), "{labels:?}");
        assert!(!labels.contains(&"high".to_string()), "{labels:?}");
        assert!(!labels.contains(&"max".to_string()), "{labels:?}");

        ui.model.menu_effort_model = Some("beta".into());
        let no_efforts = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&no_efforts).unwrap();
        let text = visible_text(&no_efforts);
        assert!(
            text.contains("reports no reasoning-effort granularity"),
            "{text}"
        );
        let count = walk(&no_efforts.root)
            .into_iter()
            .filter(|node| matches!(node, UiNode::Button { action, .. } if action == "model.select_effort"))
            .count();
        assert_eq!(count, 1, "only the explicit no-effort choice is offered");
    }

    #[test]
    fn composer_renders_pasted_image_attachments_and_vision_warning() {
        let mut ui = ui_with_discovered();
        let data_uri = clevis_ui::png_data_uri(BANANA_PNG);
        ui.chats
            .get_mut("ws-demo-s1")
            .unwrap()
            .pending_images
            .push(PendingImageView {
                key: "img-1.png".into(),
                mime: "image/png".into(),
                width: Some(64),
                height: Some(32),
                data_uri,
            });
        let chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&chat).unwrap();
        let input = find_node(&chat, "banana.input").unwrap();
        let UiNode::TextInput {
            image_paste_action, ..
        } = input
        else {
            panic!("input");
        };
        assert_eq!(image_paste_action.as_deref(), Some("chat.paste_image"));
        assert!(find_node(&chat, "banana.composer.attachment.0.image").is_some());
        let UiNode::IconButton {
            action, payload, ..
        } = find_node(&chat, "banana.composer.attachment.0.remove").unwrap()
        else {
            panic!("remove button");
        };
        assert_eq!(action, "chat.remove_image");
        assert_eq!(payload, &Some(json!({"index": 0})));
        assert!(find_node(&chat, "banana.composer.vision_warning").is_none());

        ui.model.discovered[0].vision = Some(false);
        let warning = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&warning).unwrap();
        assert!(find_node(&warning, "banana.composer.vision_warning").is_some());
        let selection = model_ui::effective_selection(&ui, "ws-demo-s1");
        assert_eq!(model_ui::vision_support(&ui, &selection), Some(false));
    }

    #[test]
    fn banana_chat_shows_missing_dependency_warning_and_recovers() {
        let mut ui = sample_ui();
        ui.active_session_id = BANANA_SINGLETON_SESSION_ID.into();
        ui.missing_dependencies = vec!["/common/clevis-gateway".into()];
        let chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&chat).unwrap();
        let warning = find_node(&chat, "banana.chat.dependency_warning").expect("warning card");
        match warning {
            UiNode::Card { tone, .. } => assert_eq!(*tone, Some(UiTone::Danger)),
            _ => panic!("warning card expected"),
        }
        let text = visible_text(&chat).to_lowercase();
        assert!(text.contains("gateway unavailable"), "{text}");
        assert!(
            text.contains("missing dependency /common/clevis-gateway"),
            "{text}"
        );
        assert!(find_node(&chat, "banana.input").is_some());
        assert!(find_node(&chat, "banana.model.selector").is_some());

        // Normal project sessions do not show the Banana capability warning.
        ui.active_session_id = "ws-demo-s1".into();
        let normal_chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&normal_chat).unwrap();
        assert!(find_node(&normal_chat, "banana.chat.dependency_warning").is_none());

        // Once the gateway is active again the warning disappears.
        ui.active_session_id = BANANA_SINGLETON_SESSION_ID.into();
        ui.missing_dependencies.clear();
        let recovered = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&recovered).unwrap();
        assert!(find_node(&recovered, "banana.chat.dependency_warning").is_none());
        assert!(find_node(&recovered, "banana.input").is_some());
        assert!(find_node(&recovered, "banana.model.selector").is_some());
    }

    #[test]
    fn derive_messages_keeps_storage_image_references_without_base64() {
        let mut user = entry(ContextRole::User, "");
        user.images = Some(vec![agent_contracts::ContextImage {
            key: "img-1.png".into(),
            mime: "image/png".into(),
            width: Some(64),
            height: Some(32),
        }]);
        let messages = derive_messages(&[user]);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].images.len(), 1);
        assert_eq!(messages[0].images[0].key, "img-1.png");
        assert!(messages[0].images[0].data_uri.is_none());
        let wire = serde_json::to_string(&messages).unwrap();
        assert!(!wire.contains("base64"));
    }

    #[test]
    fn in_flight_and_history_show_working_reasoning_and_tool_cards() {
        let mut ui = sample_ui();
        {
            let chat = ui.chats.get_mut("ws-demo-s1").unwrap();
            chat.status = "running".into();
            let optimistic = ChatMessageView {
                role: "user".into(),
                text: "run list".into(),
                images: Vec::new(),
                reasoning: String::new(),
                tool_calls: Vec::new(),
            };
            chat.messages.push(optimistic.clone());
            chat.optimistic_user = Some(optimistic);
            chat.model_stream = Some(model_ui::ModelStreamView {
                phase: "streaming".into(),
                reasoning: "checking the visible controls".into(),
                text: "partial answer".into(),
                tool_calls: vec![model_ui::ModelStreamToolCall {
                    index: 0,
                    id: Some("call_1".into()),
                    name: "list".into(),
                    arguments: "{}".into(),
                }],
                ..model_ui::ModelStreamView::default()
            });
        }
        let running = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&running).unwrap();
        assert!(find_node(&running, "banana.chat.working").is_some());
        assert!(find_node(&running, "banana.chat.working.spinner").is_some());
        let UiNode::Text { text, .. } = find_node(&running, "banana.chat.working.text").unwrap()
        else {
            panic!("working text");
        };
        assert_eq!(text, "Working…");
        assert!(matches!(
            find_node(&running, "banana.chat.message.2").unwrap(),
            UiNode::Card { .. }
        ));
        let UiNode::Markdown {
            text, reasoning, ..
        } = find_node(&running, "banana.chat.streaming.markdown").unwrap()
        else {
            panic!("streaming markdown");
        };
        assert_eq!(text, "partial answer");
        assert_eq!(reasoning.as_deref(), Some("checking the visible controls"));
        let UiNode::ToolCallCard { name, status, .. } =
            find_node(&running, "banana.chat.streaming.tool.0").unwrap()
        else {
            panic!("streaming tool card");
        };
        assert_eq!(name, "list");
        assert_eq!(*status, clevis_ui::UiToolStatus::Running);

        {
            let chat = ui.chats.get_mut("ws-demo-s1").unwrap();
            chat.status = "completed".into();
            chat.model_stream = None;
            chat.optimistic_user = None;
            chat.messages = vec![
                ChatMessageView {
                    role: "user".into(),
                    text: "run list".into(),
                    images: Vec::new(),
                    reasoning: String::new(),
                    tool_calls: Vec::new(),
                },
                ChatMessageView {
                    role: "assistant".into(),
                    text: "Done answer".into(),
                    images: Vec::new(),
                    reasoning: "history thinking".into(),
                    tool_calls: vec![ChatToolCallView {
                        id: "call_1".into(),
                        name: "list".into(),
                        arguments: json!({}),
                        status: "completed".into(),
                        duration_ms: Some(35),
                        result: Some("{\"ok\":true,\"count\":3}".into()),
                    }],
                },
            ];
        }
        let done = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&done).unwrap();
        assert!(find_node(&done, "banana.chat.working").is_none());
        assert!(find_node(&done, "banana.chat.streaming").is_none());
        assert!(matches!(
            find_node(&done, "banana.chat.message.2").unwrap(),
            UiNode::Pane {
                padding: Some(12),
                ..
            }
        ));
        let UiNode::Markdown {
            text, reasoning, ..
        } = find_node(&done, "banana.chat.message.2.markdown").unwrap()
        else {
            panic!("history markdown");
        };
        assert_eq!(text, "Done answer");
        assert_eq!(reasoning.as_deref(), Some("history thinking"));
        let UiNode::ToolCallCard {
            name,
            summary,
            status,
            duration_ms,
            detail,
            ..
        } = find_node(&done, "banana.chat.message.2.tool.0").unwrap()
        else {
            panic!("history tool card");
        };
        assert_eq!(name, "list");
        assert_eq!(summary, "no arguments");
        assert_eq!(*status, clevis_ui::UiToolStatus::Success);
        assert_eq!(*duration_ms, Some(35));
        assert!(detail.as_deref().unwrap().contains("ok"));
    }

    #[test]
    fn many_long_messages_with_reasoning_stay_within_contribution_budget() {
        let mut ui = sample_ui();
        let chat = ui.chats.get_mut("ws-demo-s1").unwrap();
        chat.messages = (0..30)
            .map(|index| ChatMessageView {
                role: "assistant".into(),
                text: format!("answer {index} {}", "答".repeat(1500)),
                images: Vec::new(),
                reasoning: format!("thinking {index} {}", "思".repeat(1500)),
                tool_calls: vec![ChatToolCallView {
                    id: format!("call_{index}"),
                    name: "list".into(),
                    arguments: json!({"target": "banana.input", "note": "参".repeat(200)}),
                    status: "completed".into(),
                    duration_ms: Some(12),
                    result: Some("结".repeat(600)),
                }],
            })
            .collect();
        let chat = build_chat_contribution(&ui, None);
        clevis_ui::validate_contribution(&chat).unwrap();
    }
}
