//! Banana-specific state machine and animation. Shared geometry lives in agent-contracts.

mod animation;
mod state;

pub use agent_contracts::{Point, Rect};
pub use animation::{ease_in_out_cubic, FlightAnimation};
pub use state::{BananaMachine, BananaState};
