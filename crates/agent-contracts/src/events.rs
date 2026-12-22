use serde::{Deserialize, Serialize};

use crate::Point;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    Thinking { goal: String },
    Flying { target: Point, action: String },
    Acting { action: String },
    Idle,
    Failed { error: String },
}
