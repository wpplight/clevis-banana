use crate::error::WorkspaceError;
use crate::types::{MAX_NAME_BYTES, MAX_PATH_BYTES, MAX_SESSION_ID_BYTES, MAX_WORKSPACE_ID_BYTES};

/// Validate a workspace id.
///
/// Workspace ids are 1..=128 bytes, start with an ASCII letter or digit and
/// contain only ASCII letters, digits, `.`, `_` and `-`. Surrounding
/// whitespace and control characters are rejected.
pub fn validate_workspace_id(id: &str) -> Result<(), WorkspaceError> {
    if id.is_empty() {
        return Err(WorkspaceError::InvalidRequest(
            "workspace id must not be empty".into(),
        ));
    }
    if id.trim() != id {
        return Err(WorkspaceError::InvalidRequest(
            "workspace id must not contain surrounding whitespace".into(),
        ));
    }
    if id.len() > MAX_WORKSPACE_ID_BYTES {
        return Err(WorkspaceError::InvalidRequest(format!(
            "workspace id exceeds {MAX_WORKSPACE_ID_BYTES} bytes"
        )));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(WorkspaceError::InvalidRequest(
            "workspace id must start with an ASCII letter or digit".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(WorkspaceError::InvalidRequest(
            "workspace id may only contain ASCII letters, digits, '.', '_' and '-'".into(),
        ));
    }
    Ok(())
}

/// Validate a session id.
///
/// Session ids must be non-empty, <=256 bytes, free of control characters and
/// unchanged by `trim()` (no surrounding whitespace).
pub fn validate_session_id(id: &str) -> Result<(), WorkspaceError> {
    if id.trim().is_empty() {
        return Err(WorkspaceError::InvalidRequest(
            "session id must not be empty".into(),
        ));
    }
    if id.trim() != id {
        return Err(WorkspaceError::InvalidRequest(
            "session id must not contain surrounding whitespace".into(),
        ));
    }
    if id.len() > MAX_SESSION_ID_BYTES {
        return Err(WorkspaceError::InvalidRequest(format!(
            "session id exceeds {MAX_SESSION_ID_BYTES} bytes"
        )));
    }
    if id.chars().any(char::is_control) {
        return Err(WorkspaceError::InvalidRequest(
            "session id must not contain control characters".into(),
        ));
    }
    Ok(())
}

/// Validate a workspace display name.
///
/// Names must be non-empty after trimming, <=256 bytes after trimming and
/// free of control characters. Callers persist the trimmed text.
pub fn validate_workspace_name(name: &str) -> Result<(), WorkspaceError> {
    if name.chars().any(char::is_control) {
        return Err(WorkspaceError::InvalidRequest(
            "workspace name must not contain control characters".into(),
        ));
    }
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(WorkspaceError::InvalidRequest(
            "workspace name must not be empty".into(),
        ));
    }
    if trimmed.len() > MAX_NAME_BYTES {
        return Err(WorkspaceError::InvalidRequest(format!(
            "workspace name exceeds {MAX_NAME_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Validate a workspace directory path.
///
/// Paths must be non-empty after trimming, <=4096 bytes after trimming and
/// free of control characters. No filesystem access or absolute-path check is
/// performed. Callers persist the trimmed text.
pub fn validate_workspace_path(dir_path: &str) -> Result<(), WorkspaceError> {
    if dir_path.chars().any(char::is_control) {
        return Err(WorkspaceError::InvalidRequest(
            "workspace dir_path must not contain control characters".into(),
        ));
    }
    let trimmed = dir_path.trim();
    if trimmed.is_empty() {
        return Err(WorkspaceError::InvalidRequest(
            "workspace dir_path must not be empty".into(),
        ));
    }
    if trimmed.len() > MAX_PATH_BYTES {
        return Err(WorkspaceError::InvalidRequest(format!(
            "workspace dir_path exceeds {MAX_PATH_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Validate an optional session display name.
///
/// Session names are stored verbatim: when present they must be non-empty,
/// <=256 bytes, free of control characters and unchanged by `trim()`.
pub(crate) fn validate_session_name(name: &str) -> Result<(), WorkspaceError> {
    if name.trim().is_empty() {
        return Err(WorkspaceError::InvalidRequest(
            "session name must not be empty".into(),
        ));
    }
    if name.trim() != name {
        return Err(WorkspaceError::InvalidRequest(
            "session name must not contain surrounding whitespace".into(),
        ));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(WorkspaceError::InvalidRequest(format!(
            "session name exceeds {MAX_NAME_BYTES} bytes"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(WorkspaceError::InvalidRequest(
            "session name must not contain control characters".into(),
        ));
    }
    Ok(())
}
