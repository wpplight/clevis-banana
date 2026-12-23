use thiserror::Error;

/// Error type returned by the workspace registry and its storage adapters.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WorkspaceError {
    #[error("invalid workspace request: {0}")]
    InvalidRequest(String),
    #[error("workspace resource not found: {0}")]
    NotFound(String),
    #[error("workspace resource conflict: {0}")]
    Conflict(String),
    #[error("preset not allowed: {0}")]
    PresetNotAllowed(String),
    #[error("reserved session id: {0}")]
    ReservedSessionId(String),
    #[error("workspace state is corrupt: {0}")]
    CorruptState(String),
    #[error("unsupported workspace state format version {0}")]
    UnsupportedVersion(u32),
    #[error("workspace storage is unavailable: {0}")]
    StorageUnavailable(String),
    #[error("workspace storage permission denied: {0}")]
    PermissionDenied(String),
    #[error("workspace storage error: {0}")]
    Storage(String),
    #[error("workspace encode error: {0}")]
    Encode(String),
}

impl WorkspaceError {
    /// Stable RPC error code for this error variant.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "BAD_REQUEST",
            Self::NotFound(_) => "NOT_FOUND",
            Self::Conflict(_) => "CONFLICT",
            Self::PresetNotAllowed(_) => "PRESET_NOT_ALLOWED",
            Self::ReservedSessionId(_) => "RESERVED_SESSION_ID",
            Self::CorruptState(_) => "STATE_CORRUPT",
            Self::UnsupportedVersion(_) => "STATE_VERSION",
            Self::StorageUnavailable(_) => "STATE_UNAVAILABLE",
            Self::PermissionDenied(_) => "PERMISSION_DENIED",
            Self::Storage(_) => "STATE_ERROR",
            Self::Encode(_) => "ENCODE",
        }
    }
}
