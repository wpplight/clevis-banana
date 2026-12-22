//! Deterministic session context storage and extractive compaction.

mod compaction;
mod error;
mod persist;
mod session;
mod store;

pub use compaction::{
    CompactionPolicy, DEFAULT_MAX_CHARS, DEFAULT_MAX_ENTRIES, DEFAULT_RETAIN_RECENT,
    SUMMARY_STRATEGY,
};
pub use error::ContextError;
pub use persist::{
    decode_session_state_key, import_snapshot_into_storage, session_state_key,
    stage_host_state_entries, KeyValueState, PersistentContext, LEGACY_STATE_KEY,
    MIGRATION_STAGING_KEY, SESSION_STATE_PREFIX,
};
pub use session::{
    validate_request_id, validate_session_id, MAX_REQUEST_ID_BYTES, MAX_SESSION_ID_BYTES,
};
pub use store::ContextStore;

#[cfg(test)]
mod tests;
