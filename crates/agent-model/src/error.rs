use std::collections::BTreeMap;
use std::fmt;
use std::io;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::CancelToken;

/// Stable provider-neutral error codes used by routing, retry and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorCode {
    MissingCredential,
    InvalidConfig,
    InvalidRequest,
    Auth,
    Quota,
    RateLimit,
    ContextWindowExceeded,
    ContentRefused,
    Timeout,
    Transport,
    Server,
    HttpStatus,
    DiscoveryFailed,
    EgressFailed,
    MalformedResponse,
    StreamClosed,
    InvalidToolArguments,
    EmptyResponse,
    UnsupportedContent,
    UnsupportedOption,
    Cancelled,
    Unknown,
}

impl ProviderErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingCredential => "missing_credential",
            Self::InvalidConfig => "invalid_config",
            Self::InvalidRequest => "invalid_request",
            Self::Auth => "auth",
            Self::Quota => "quota",
            Self::RateLimit => "rate_limit",
            Self::ContextWindowExceeded => "context_window_exceeded",
            Self::ContentRefused => "content_refused",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::Server => "server",
            Self::HttpStatus => "http_status",
            Self::DiscoveryFailed => "discovery_failed",
            Self::EgressFailed => "egress_failed",
            Self::MalformedResponse => "malformed_response",
            Self::StreamClosed => "stream_closed",
            Self::InvalidToolArguments => "invalid_tool_arguments",
            Self::EmptyResponse => "empty_response",
            Self::UnsupportedContent => "unsupported_content",
            Self::UnsupportedOption => "unsupported_option",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for ProviderErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Diagnostic provider failure; never contains API keys or request headers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderError {
    pub code: ProviderErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

impl ProviderError {
    pub fn new(code: ProviderErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            status: None,
            retry_after_ms: None,
            request_id: None,
            provider: None,
        }
    }

    pub fn missing_credential(provider: impl Into<String>, env_name: Option<&str>) -> Self {
        let message = match env_name.map(str::trim).filter(|name| !name.is_empty()) {
            Some(name) => {
                format!("missing API key: set environment variable {name} or configure api_key")
            }
            None => "missing API key: configure api_key_env/api_key or provide an auth header"
                .to_string(),
        };
        Self::new(ProviderErrorCode::MissingCredential, message).with_provider(provider)
    }

    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorCode::InvalidConfig, message)
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorCode::InvalidRequest, message)
    }

    pub fn cancelled() -> Self {
        Self::new(ProviderErrorCode::Cancelled, "request cancelled")
    }

    pub fn malformed_response(provider: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ProviderErrorCode::MalformedResponse, message).with_provider(provider)
    }

    pub fn stream_closed(provider: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ProviderErrorCode::StreamClosed, message).with_provider(provider)
    }

    pub fn invalid_tool_arguments(tool: &str, detail: impl Into<String>) -> Self {
        Self::new(
            ProviderErrorCode::InvalidToolArguments,
            format!(
                "tool call \"{tool}\" has invalid arguments: {}",
                detail.into()
            ),
        )
    }

    pub fn empty_response(provider: impl Into<String>) -> Self {
        Self::new(
            ProviderErrorCode::EmptyResponse,
            "provider completed with no content blocks",
        )
        .with_provider(provider)
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    pub fn with_retry_after(mut self, retry_after_ms: Option<u64>) -> Self {
        self.retry_after_ms = retry_after_ms;
        self
    }

    pub fn with_request_id(mut self, request_id: Option<String>) -> Self {
        self.request_id = request_id;
        self
    }

    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    pub fn is_retryable(&self) -> bool {
        matches!(
            self.code,
            ProviderErrorCode::Timeout
                | ProviderErrorCode::Transport
                | ProviderErrorCode::RateLimit
                | ProviderErrorCode::Server
                | ProviderErrorCode::StreamClosed
                | ProviderErrorCode::EmptyResponse
        )
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)?;
        if let Some(provider) = &self.provider {
            write!(f, " [provider={provider}]")?;
        }
        if let Some(status) = self.status {
            write!(f, " [status={status}]")?;
        }
        if let Some(request_id) = &self.request_id {
            write!(f, " [request_id={request_id}]")?;
        }
        if let Some(retry_after_ms) = self.retry_after_ms {
            write!(f, " [retry_after_ms={retry_after_ms}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for ProviderError {}

/// Recognize context-window overflow wording across provider families.
pub fn is_context_overflow(detail: &str) -> bool {
    let text = detail.to_ascii_lowercase();
    [
        "context length",
        "context window",
        "context_length_exceeded",
        "context_window_exceeded",
        "maximum context",
        "max context",
        "too many tokens",
        "prompt is too long",
        "input is too long",
        "token limit",
        "context size",
        "exceeds the context",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Recognize exhausted account quota/balance wording.
pub fn is_quota_error(detail: &str) -> bool {
    let text = detail.to_ascii_lowercase();
    [
        "insufficient_quota",
        "insufficient quota",
        "insufficient balance",
        "quota exceeded",
        "exceeded your current quota",
        "credit balance",
        "out of credits",
        "balance exhausted",
        "billing hard limit",
        "exceeded your quota",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Recognize content-policy refusal wording.
pub fn is_content_refusal(detail: &str) -> bool {
    let text = detail.to_ascii_lowercase();
    [
        "content_filter",
        "content filter",
        "content policy",
        "safety policy",
        "safety block",
        "refused to answer",
        "refusal",
        "blocked by safety",
        "prohibited content",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Map an HTTP status plus error detail to a stable error code.
pub fn classify_status(status: u16, detail: &str) -> ProviderErrorCode {
    let lower = detail.to_ascii_lowercase();
    if is_context_overflow(&lower) {
        return ProviderErrorCode::ContextWindowExceeded;
    }
    if is_content_refusal(&lower) {
        return ProviderErrorCode::ContentRefused;
    }
    match status {
        401 | 403 => ProviderErrorCode::Auth,
        _ if is_quota_error(&lower) => ProviderErrorCode::Quota,
        429 => ProviderErrorCode::RateLimit,
        408 => ProviderErrorCode::Timeout,
        400 | 404 | 413 | 422 => ProviderErrorCode::InvalidRequest,
        500..=599 => ProviderErrorCode::Server,
        _ => ProviderErrorCode::HttpStatus,
    }
}

/// Classify an in-band error event that carries no HTTP status.
pub fn classify_text(detail: &str) -> ProviderErrorCode {
    let lower = detail.to_ascii_lowercase();
    if is_context_overflow(&lower) {
        return ProviderErrorCode::ContextWindowExceeded;
    }
    if is_content_refusal(&lower) {
        return ProviderErrorCode::ContentRefused;
    }
    if is_quota_error(&lower) {
        return ProviderErrorCode::Quota;
    }
    if lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
    {
        return ProviderErrorCode::RateLimit;
    }
    if lower.contains("overloaded")
        || lower.contains("temporarily unavailable")
        || lower.contains("internal")
        || lower.contains("server_error")
        || lower.contains("server error")
    {
        return ProviderErrorCode::Server;
    }
    if lower.contains("authentication")
        || lower.contains("unauthorized")
        || lower.contains("invalid api key")
        || lower.contains("permission")
    {
        return ProviderErrorCode::Auth;
    }
    if lower.contains("invalid request") || lower.contains("invalid_request") {
        return ProviderErrorCode::InvalidRequest;
    }
    ProviderErrorCode::Unknown
}

/// Extract a safe human message and a classification detail from a provider error body.
pub(crate) fn parse_error_body(body: &[u8]) -> (String, String) {
    let raw = String::from_utf8_lossy(body).trim().to_string();
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        let mut message = None;
        let mut detail_parts = Vec::new();
        if let Some(error) = value.get("error") {
            if let Some(text) = error.as_str() {
                message = Some(text.to_string());
                detail_parts.push(text.to_string());
            } else if let Some(object) = error.as_object() {
                if let Some(text) = object.get("message").and_then(Value::as_str) {
                    message = Some(text.to_string());
                    detail_parts.push(text.to_string());
                }
                for key in ["type", "code", "status"] {
                    if let Some(field) = object.get(key) {
                        if let Some(text) = field.as_str() {
                            detail_parts.push(text.to_string());
                        } else if !field.is_null() {
                            detail_parts.push(field.to_string());
                        }
                    }
                }
            }
        }
        if message.is_none() {
            for key in ["message", "error_msg", "detail"] {
                if let Some(text) = value.get(key).and_then(Value::as_str) {
                    message = Some(text.to_string());
                    detail_parts.push(text.to_string());
                    break;
                }
            }
        }
        for key in ["type", "code", "status"] {
            if let Some(text) = value.get(key).and_then(Value::as_str) {
                detail_parts.push(text.to_string());
            }
        }
        if let Some(message) = message {
            return (message, detail_parts.join(" "));
        }
    }
    let truncated = truncate_text(&raw, 600);
    (truncated.clone(), truncated)
}

/// Extract a provider-requested retry delay from response headers.
pub(crate) fn retry_after_ms(headers: &BTreeMap<String, String>) -> Option<u64> {
    if let Some(raw) = headers.get("retry-after-ms") {
        if let Ok(ms) = raw.trim().parse::<f64>() {
            if ms.is_finite() && ms > 0.0 {
                return Some(ms.ceil() as u64);
            }
        }
    }
    let raw = headers.get("retry-after")?;
    let seconds = raw.trim().parse::<f64>().ok()?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    Some((seconds * 1000.0).ceil() as u64)
}

/// Extract a provider request identifier from response headers.
pub(crate) fn request_id_from_headers(headers: &BTreeMap<String, String>) -> Option<String> {
    for name in [
        "request-id",
        "x-request-id",
        "x-amzn-requestid",
        "x-goog-request-id",
        "x-goog-requestid",
    ] {
        if let Some(value) = headers.get(name) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Redact known secret values from diagnostic text.
pub(crate) fn redact_secrets_in_text(text: &str, secrets: &[String]) -> String {
    let mut output = text.to_string();
    let mut ordered = secrets
        .iter()
        .filter(|secret| !secret.trim().is_empty())
        .collect::<Vec<_>>();
    ordered.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    for secret in ordered {
        if output.contains(secret.as_str()) {
            output = output.replace(secret.as_str(), "<redacted>");
        }
    }
    output
}

pub(crate) fn sanitize_error(mut error: ProviderError, secrets: &[String]) -> ProviderError {
    error.message = redact_secrets_in_text(&error.message, secrets);
    error
}

pub(crate) fn is_sensitive_header_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "authorization",
        "api-key",
        "apikey",
        "x-goog-api-key",
        "token",
        "secret",
        "cookie",
        "password",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub(crate) fn collect_sensitive_header_values(headers: &BTreeMap<String, String>) -> Vec<String> {
    headers
        .iter()
        .filter(|(name, _)| is_sensitive_header_name(name))
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

pub(crate) fn truncate_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

/// Map a transport IO failure while respecting cooperative cancellation.
pub(crate) fn map_io_error(
    error: &io::Error,
    cancel: Option<&CancelToken>,
    provider: &str,
) -> ProviderError {
    if cancel.map(CancelToken::is_cancelled).unwrap_or(false) {
        return ProviderError::cancelled().with_provider(provider);
    }
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
            ProviderError::new(ProviderErrorCode::Timeout, "request timed out")
                .with_provider(provider)
        }
        _ => ProviderError::new(
            ProviderErrorCode::Transport,
            format!("HTTP transport error: {error}"),
        )
        .with_provider(provider),
    }
}

/// Build a provider HTTP error from a non-2xx response.
pub(crate) fn http_error(
    provider: &str,
    status: u16,
    headers: &BTreeMap<String, String>,
    body: &[u8],
) -> ProviderError {
    let (message, detail) = parse_error_body(body);
    let code = classify_status(status, &detail);
    ProviderError::new(code, message)
        .with_status(status)
        .with_retry_after(retry_after_ms(headers))
        .with_request_id(request_id_from_headers(headers))
        .with_provider(provider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_classification_covers_context_quota_and_auth() {
        assert_eq!(
            classify_status(400, "This model's maximum context length is 8192 tokens"),
            ProviderErrorCode::ContextWindowExceeded
        );
        assert_eq!(
            classify_status(429, "insufficient_quota: check billing"),
            ProviderErrorCode::Quota
        );
        assert_eq!(
            classify_status(429, "rate limit"),
            ProviderErrorCode::RateLimit
        );
        assert_eq!(classify_status(401, "bad key"), ProviderErrorCode::Auth);
        assert_eq!(
            classify_status(503, "overloaded"),
            ProviderErrorCode::Server
        );
        assert_eq!(
            classify_status(400, "content policy violation"),
            ProviderErrorCode::ContentRefused
        );
    }

    #[test]
    fn retry_after_and_request_id_are_parsed() {
        let mut headers = BTreeMap::new();
        headers.insert("retry-after".into(), "2".into());
        headers.insert("x-request-id".into(), "req-123".into());
        assert_eq!(retry_after_ms(&headers), Some(2000));
        assert_eq!(
            request_id_from_headers(&headers).as_deref(),
            Some("req-123")
        );
    }

    #[test]
    fn error_body_parsing_supports_openai_anthropic_and_gemini_shapes() {
        let (message, detail) = parse_error_body(
            br#"{"error":{"message":"bad request","type":"invalid_request_error","code":"context_length_exceeded"}}"#,
        );
        assert_eq!(message, "bad request");
        assert!(detail.contains("context_length_exceeded"));
        let (message, _) = parse_error_body(
            br#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        );
        assert_eq!(message, "busy");
        let (message, detail) = parse_error_body(
            br#"{"error":{"code":429,"message":"quota","status":"RESOURCE_EXHAUSTED"}}"#,
        );
        assert_eq!(message, "quota");
        assert!(detail.contains("RESOURCE_EXHAUSTED"));
    }
}
