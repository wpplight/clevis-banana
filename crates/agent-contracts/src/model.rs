use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AgentPreset, ContextEntry, Rect, ToolSchema, UiElement};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    List,
    Click,
    Type,
    Scroll,
    Drag,
    Screenshot,
}

impl ActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Click => "click",
            Self::Type => "type",
            Self::Scroll => "scroll",
            Self::Drag => "drag",
            Self::Screenshot => "screenshot",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentAction {
    pub kind: ActionKind,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub delta: Option<Rect>,
    #[serde(default)]
    pub to: Option<Rect>,
}

impl AgentAction {
    pub fn list() -> Self {
        Self {
            kind: ActionKind::List,
            target: None,
            text: None,
            delta: None,
            to: None,
        }
    }

    pub fn click(target: impl Into<String>) -> Self {
        Self {
            kind: ActionKind::Click,
            target: Some(target.into()),
            text: None,
            delta: None,
            to: None,
        }
    }

    pub fn type_text(target: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            kind: ActionKind::Type,
            target: Some(target.into()),
            text: Some(text.into()),
            delta: None,
            to: None,
        }
    }

    pub fn describe(&self) -> String {
        match self.kind {
            ActionKind::List => "list UI elements".into(),
            ActionKind::Screenshot => "capture screenshot".into(),
            ActionKind::Click => format!("click {}", self.target.as_deref().unwrap_or("<missing>")),
            ActionKind::Type => format!(
                "type into {}: {}",
                self.target.as_deref().unwrap_or("<missing>"),
                self.text.as_deref().unwrap_or("")
            ),
            ActionKind::Scroll => {
                format!("scroll {}", self.target.as_deref().unwrap_or("viewport"))
            }
            ActionKind::Drag => format!("drag {}", self.target.as_deref().unwrap_or("<missing>")),
        }
    }

    pub fn arguments(&self) -> Value {
        serde_json::json!({
            "target": self.target,
            "text": self.text,
            "delta": self.delta,
            "to": self.to,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub actions: Vec<AgentAction>,
}

impl Plan {
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelRequest {
    pub goal: String,
    pub history: Vec<ContextEntry>,
    pub elements: Vec<UiElement>,
    pub tools: Vec<ToolSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub preset: AgentPreset,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelResponse {
    pub plan: Plan,
    #[serde(default)]
    pub rationale: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_plan_rejects_shell() {
        assert!(Plan::from_json(br#"{"actions":[{"kind":"shell","command":"id"}]}"#).is_err());
        assert!(
            Plan::from_json(br#"{"actions":[{"kind":"click","target":"banana.button"}]}"#).is_ok()
        );
    }
}
