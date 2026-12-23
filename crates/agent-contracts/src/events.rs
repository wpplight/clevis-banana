use serde::{Deserialize, Serialize};

use crate::{AgentPreset, Point};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    Thinking {
        goal: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default)]
        preset: AgentPreset,
    },
    Flying {
        target: Point,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default)]
        preset: AgentPreset,
    },
    Acting {
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default)]
        preset: AgentPreset,
    },
    Idle {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default)]
        preset: AgentPreset,
    },
    Failed {
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default)]
        preset: AgentPreset,
    },
}

impl AgentEvent {
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Thinking { session_id, .. }
            | Self::Flying { session_id, .. }
            | Self::Acting { session_id, .. }
            | Self::Idle { session_id, .. }
            | Self::Failed { session_id, .. } => session_id.as_deref(),
        }
    }

    pub fn preset(&self) -> AgentPreset {
        match self {
            Self::Thinking { preset, .. }
            | Self::Flying { preset, .. }
            | Self::Acting { preset, .. }
            | Self::Idle { preset, .. }
            | Self::Failed { preset, .. } => *preset,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_events_default_metadata_and_new_fields_round_trip() {
        let legacy: AgentEvent =
            serde_json::from_str(r#"{"type":"thinking","goal":"do it"}"#).unwrap();
        assert_eq!(legacy.session_id(), None);
        assert_eq!(legacy.preset(), AgentPreset::Normal);

        let event = AgentEvent::Acting {
            action: "click banana.button".into(),
            session_id: Some("banana-singleton".into()),
            preset: AgentPreset::Banana,
        };
        assert_eq!(event.session_id(), Some("banana-singleton"));
        assert_eq!(event.preset(), AgentPreset::Banana);
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], "acting");
        assert_eq!(value["preset"], "banana");
        assert_eq!(value["session_id"], "banana-singleton");
        let decoded: AgentEvent = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, event);

        let idle: AgentEvent = serde_json::from_str(r#"{"type":"idle"}"#).unwrap();
        assert_eq!(
            idle,
            AgentEvent::Idle {
                session_id: None,
                preset: AgentPreset::Normal,
            }
        );
    }
}
