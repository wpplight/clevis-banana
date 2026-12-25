use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Point;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRisk {
    Safe,
    Navigate,
    Mutating,
}

/// Session preset that controls which tool pack is visible.
///
/// `Normal` exposes only the closed UI tool set. `Banana` adds the
/// Clevis gateway tools (`clevis.discover`, `clevis.describe`,
/// `clevis.invoke`). Presets never add tools globally: the registry filters
/// per call scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPreset {
    #[default]
    Normal,
    Banana,
}

impl AgentPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Banana => "banana",
        }
    }
}

/// Per-session tool scope. The default is an unscoped normal session so
/// legacy callers never receive the banana-only omnipotent tools.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolScope {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub preset: AgentPreset,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub risk: ToolRisk,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRegistration {
    pub schema: ToolSchema,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UiElement {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub disabled: bool,
    pub bounds: Option<crate::Rect>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolListRequest {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub preset: AgentPreset,
}

impl Default for ToolListRequest {
    fn default() -> Self {
        Self {
            session_id: None,
            preset: AgentPreset::Normal,
        }
    }
}

impl From<&ToolListRequest> for ToolScope {
    fn from(request: &ToolListRequest) -> Self {
        Self {
            session_id: request.session_id.clone(),
            preset: request.preset,
        }
    }
}

/// A preset-visible tool that is currently withheld because one of its
/// capability dependencies is unavailable (for example a missing optional
/// `/common/clevis-gateway` import). The UI surfaces it as a dependency
/// warning instead of advertising the tool as usable.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnavailableTool {
    pub name: String,
    pub code: String,
    pub reason: String,
    #[serde(default)]
    pub dependency: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolListResponse {
    pub tools: Vec<ToolSchema>,
    pub elements: Vec<UiElement>,
    #[serde(default)]
    pub unavailable: Vec<UnavailableTool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub confirmed: bool,
}

/// Wire request accepted by `/agent/tools execute`.
///
/// It keeps the legacy `ToolCall` fields and adds per-session scope plus an
/// optional deadline. `ToolCall` itself stays unchanged so existing runtime
/// producers remain source-compatible.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolExecuteRequest {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub preset: AgentPreset,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl ToolExecuteRequest {
    pub fn scope(&self) -> ToolScope {
        ToolScope {
            session_id: self.session_id.clone(),
            preset: self.preset,
        }
    }

    pub fn call(&self) -> ToolCall {
        ToolCall {
            name: self.name.clone(),
            arguments: self.arguments.clone(),
            confirmed: self.confirmed,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolResult {
    pub ok: bool,
    pub output: Value,
    pub target: Option<Point>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Screenshot {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAuditOutcome {
    Ok,
    NeedsConfirmation,
    Denied,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolAuditEvent {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub caller_id: String,
    #[serde(default)]
    pub caller_mount: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    pub preset: AgentPreset,
    pub tool: String,
    #[serde(default)]
    pub target: Option<String>,
    pub confirmed: bool,
    pub outcome: ToolAuditOutcome,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub result: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolAuditQuery {
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub preset: Option<AgentPreset>,
    #[serde(default)]
    pub outcome: Option<ToolAuditOutcome>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolAuditResponse {
    pub events: Vec<ToolAuditEvent>,
    pub total: usize,
}
