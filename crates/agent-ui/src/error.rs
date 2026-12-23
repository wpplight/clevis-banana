use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterErrorKind {
    InvalidRequest,
    ElementNotFound,
    ElementDisabled,
    ElementNotEditable,
    AmbiguousElement,
    Unsupported,
    PermissionDenied,
    Timeout,
    RendererUnavailable,
    RendererError,
    InvalidResponse,
    Io,
    Transport,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterError {
    pub kind: AdapterErrorKind,
    pub message: String,
}

impl AdapterError {
    pub fn new(kind: AdapterErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(AdapterErrorKind::InvalidRequest, message)
    }

    pub fn element_not_found(message: impl Into<String>) -> Self {
        Self::new(AdapterErrorKind::ElementNotFound, message)
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self::new(AdapterErrorKind::Other, message)
    }

    /// Classifies a Clevis RPC error code/message into an adapter error while
    /// keeping the original message readable.
    pub fn from_rpc(code: Option<&str>, message: impl Into<String>) -> Self {
        let message = message.into();
        let kind = classify_rpc(code, &message);
        Self { kind, message }
    }

    /// Parses a serialized Clevis RPC error such as "PERMISSION_DENIED: ...".
    pub fn parse_rpc_text(text: &str) -> Self {
        let trimmed = text.trim();
        if let Some((code, rest)) = trimmed.split_once(": ") {
            if looks_like_rpc_code(code) {
                return Self::from_rpc(Some(code), rest);
            }
        }
        Self::from_rpc(None, trimmed)
    }
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AdapterError {}

impl From<String> for AdapterError {
    fn from(message: String) -> Self {
        Self::other(message)
    }
}

impl From<&str> for AdapterError {
    fn from(message: &str) -> Self {
        Self::other(message)
    }
}

fn looks_like_rpc_code(code: &str) -> bool {
    !code.is_empty()
        && code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn classify_rpc(code: Option<&str>, message: &str) -> AdapterErrorKind {
    let lower = message.to_ascii_lowercase();
    let code = code
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_uppercase);
    match code.as_deref() {
        Some("PERMISSION_DENIED" | "FORBIDDEN" | "UNAUTHORIZED" | "AUTH") => {
            AdapterErrorKind::PermissionDenied
        }
        Some("TIMEOUT" | "DEADLINE_EXCEEDED") => AdapterErrorKind::Timeout,
        Some("NOT_FOUND" | "UNAVAILABLE" | "RENDERER_UNAVAILABLE") => {
            AdapterErrorKind::RendererUnavailable
        }
        Some("ELEMENT_NOT_FOUND") => AdapterErrorKind::ElementNotFound,
        Some("ELEMENT_DISABLED" | "DISABLED") => AdapterErrorKind::ElementDisabled,
        Some("ELEMENT_NOT_EDITABLE") => AdapterErrorKind::ElementNotEditable,
        Some("AMBIGUOUS_ELEMENT") => AdapterErrorKind::AmbiguousElement,
        Some("UNSUPPORTED" | "NOT_SUPPORTED") => AdapterErrorKind::Unsupported,
        Some("IO_ERROR" | "IO") => AdapterErrorKind::Io,
        Some("INVALID_RESPONSE" | "BAD_RESPONSE" | "DECODE" | "ENCODE") => {
            AdapterErrorKind::InvalidResponse
        }
        Some("BAD_REQUEST" | "CONFIG") => AdapterErrorKind::InvalidRequest,
        Some("CLICK_FAILED") => classify_click_failure(&lower),
        Some("SCREENSHOT_FAILED" | "RENDERER_ERROR" | "UI_ERROR" | "TOOL_ERROR") => {
            AdapterErrorKind::RendererError
        }
        Some("TRANSPORT") => AdapterErrorKind::Transport,
        _ => classify_message(&lower),
    }
}

fn classify_click_failure(lower: &str) -> AdapterErrorKind {
    if lower.contains("unknown interactive element")
        || lower.contains("unknown or stale interactive element")
        || lower.contains("element not found")
    {
        AdapterErrorKind::ElementNotFound
    } else if lower.contains("disabled") {
        AdapterErrorKind::ElementDisabled
    } else if lower.contains("timed out") || lower.contains("timeout") {
        AdapterErrorKind::Timeout
    } else if lower.contains("not running") || lower.contains("not started") {
        AdapterErrorKind::RendererUnavailable
    } else {
        AdapterErrorKind::RendererError
    }
}

fn classify_message(lower: &str) -> AdapterErrorKind {
    if lower.contains("permission denied")
        || lower.contains("not granted")
        || lower.contains("missing from its manifest imports")
        || lower.contains("unauthorized")
    {
        AdapterErrorKind::PermissionDenied
    } else if lower.contains("timed out") || lower.contains("timeout") {
        AdapterErrorKind::Timeout
    } else if lower.contains("unknown interactive element")
        || lower.contains("element not found")
        || lower.contains("unknown or stale interactive element")
    {
        AdapterErrorKind::ElementNotFound
    } else if lower.contains("is disabled") || lower.contains("element is disabled") {
        AdapterErrorKind::ElementDisabled
    } else if lower.contains("not supported") || lower.contains("unsupported") {
        AdapterErrorKind::Unsupported
    } else if lower.contains("not found")
        || lower.contains("not running")
        || lower.contains("not started")
        || lower.contains("unavailable")
    {
        AdapterErrorKind::RendererUnavailable
    } else {
        AdapterErrorKind::RendererError
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rpc_error_codes_into_typed_kinds() {
        let denied = AdapterError::parse_rpc_text(
            "PERMISSION_DENIED: plugin agent-ui called /ui/render/r-gpui, which is missing from its manifest imports",
        );
        assert_eq!(denied.kind, AdapterErrorKind::PermissionDenied);
        assert_eq!(
            denied.message,
            "plugin agent-ui called /ui/render/r-gpui, which is missing from its manifest imports"
        );

        let timeout = AdapterError::from_rpc(
            Some("CLICK_FAILED"),
            "timed out waiting for UI thread to click x",
        );
        assert_eq!(timeout.kind, AdapterErrorKind::Timeout);

        let missing =
            AdapterError::from_rpc(Some("CLICK_FAILED"), "unknown interactive element: x");
        assert_eq!(missing.kind, AdapterErrorKind::ElementNotFound);

        let disabled =
            AdapterError::from_rpc(Some("CLICK_FAILED"), "interactive element is disabled: x");
        assert_eq!(disabled.kind, AdapterErrorKind::ElementDisabled);

        let unavailable = AdapterError::from_rpc(Some("UNAVAILABLE"), "embedded UI not started");
        assert_eq!(unavailable.kind, AdapterErrorKind::RendererUnavailable);

        let not_editable = AdapterError::from_rpc(
            Some("ELEMENT_NOT_EDITABLE"),
            "element is not editable: banana.button",
        );
        assert_eq!(not_editable.kind, AdapterErrorKind::ElementNotEditable);
        assert_eq!(
            AdapterError::parse_rpc_text("ELEMENT_NOT_EDITABLE: element is not editable: remote:x")
                .kind,
            AdapterErrorKind::ElementNotEditable
        );
    }
}
