//! Shared, serializable contracts for the /agent/** plugin family.
//!
//! This crate is foundation-level: no Clevis runtime, GPUI or provider SDK.

mod context;
mod events;
mod gateway;
mod geometry;
mod model;
mod runtime;
mod tools;

pub use context::*;
pub use events::*;
pub use gateway::*;
pub use geometry::{Point, Rect};
pub use model::*;
pub use runtime::*;
pub use tools::*;
