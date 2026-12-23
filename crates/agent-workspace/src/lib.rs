//! Persistent project workspace and session registry core.
//!
//! This crate is storage-agnostic: the plugin wrapper provides a
//! `/common/storage` adapter through [`WorkspaceStorage`]. Records are stored
//! under hex-encoded keys so arbitrary valid session ids map to safe storage
//! keys.

mod error;
mod registry;
mod types;
mod validation;

pub use error::WorkspaceError;
pub use registry::WorkspaceRegistry;
pub use types::{
    decode_session_key, decode_workspace_key, session_key, workspace_key, Session, Workspace,
    WorkspaceStorage, MAX_NAME_BYTES, MAX_PATH_BYTES, MAX_SESSION_ID_BYTES, MAX_WORKSPACE_ID_BYTES,
    RECORD_FORMAT_VERSION, SESSION_KEY_PREFIX, WORKSPACE_KEY_PREFIX, WORKSPACE_MOUNT_PATH,
    WORKSPACE_PLUGIN_ID,
};
pub use validation::{
    validate_session_id, validate_workspace_id, validate_workspace_name, validate_workspace_path,
};

#[cfg(test)]
mod tests;
