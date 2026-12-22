use serde::{Deserialize, Serialize};

use crate::{AgentAction, AgentEvent};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    pub session_id: String,
    pub goal: String,
    #[serde(default)]
    pub confirmed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunResponse {
    pub session_id: String,
    pub goal: String,
    pub rationale: Option<String>,
    pub actions: Vec<AgentAction>,
    pub events: Vec<AgentEvent>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeStatus {
    pub plugin: String,
    pub mode: String,
    pub last_goal: Option<String>,
}
