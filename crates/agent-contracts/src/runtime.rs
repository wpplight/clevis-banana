use serde::{Deserialize, Serialize};

use crate::{AgentAction, AgentEvent, AgentPreset};

pub const BANANA_SINGLETON_SESSION_ID: &str = "banana-singleton";
pub const DEFAULT_RUNTIME_MAX_STEPS: u32 = 8;
pub const DEFAULT_RUNTIME_TIMEOUT_MS: u64 = 120_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    pub session_id: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub preset: AgentPreset,
    #[serde(default)]
    pub max_steps: Option<u32>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub resume: bool,
    /// Cancel pending confirmation tool calls instead of executing them.
    /// Requires `resume=true`.
    #[serde(default)]
    pub cancel_pending: bool,
    /// Optional provider route selected for this run's model requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Optional model id selected for this run's model requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional reasoning/thinking effort selected for this run's model requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Optional storage-backed images attached to this run's user message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<crate::ContextImage>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    #[default]
    Completed,
    AwaitingConfirmation,
    Denied,
    Error,
    MaxSteps,
    Timeout,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeFailure {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default)]
    pub retryable: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRequest {
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CancelResponse {
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub active_runs: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunResponse {
    pub session_id: String,
    pub goal: String,
    pub rationale: Option<String>,
    pub actions: Vec<AgentAction>,
    pub events: Vec<AgentEvent>,
    #[serde(default)]
    pub preset: AgentPreset,
    #[serde(default)]
    pub status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default)]
    pub steps: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_confirmation: Option<Vec<PendingToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RuntimeFailure>,
    #[serde(default)]
    pub resumable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeStatus {
    pub plugin: String,
    pub mode: String,
    pub last_goal: Option<String>,
    #[serde(default)]
    pub max_steps: u32,
    #[serde(default)]
    pub timeout_ms: u64,
    /// Banana-preset tools currently withheld because a capability dependency
    /// (for example /common/clevis-gateway) is unavailable.
    #[serde(default)]
    pub unavailable_tools: Vec<crate::UnavailableTool>,
}
