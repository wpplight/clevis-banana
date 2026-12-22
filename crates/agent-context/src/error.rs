use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ContextError {
    #[error("invalid context request: {0}")]
    InvalidRequest(String),
    #[error("context state is corrupt: {0}")]
    CorruptState(String),
    #[error("unsupported context state format version {0}")]
    UnsupportedVersion(u32),
    #[error("context state migration failed: {0}")]
    Migration(String),
    #[error("context idempotency conflict: {0}")]
    IdempotencyConflict(String),
    #[error("context storage permission denied: {0}")]
    PermissionDenied(String),
    #[error("context state storage is unavailable: {0}")]
    StorageUnavailable(String),
    #[error("context state storage error: {0}")]
    Storage(String),
    #[error("context encode error: {0}")]
    Encode(String),
}
