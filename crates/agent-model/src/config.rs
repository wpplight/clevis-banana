use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::capabilities::ModelCapabilityOverride;
use crate::egress::EgressConfig;
use crate::error::ProviderError;
use crate::types::GenerationOptions;

/// Supported provider wire protocols.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    #[default]
    Mock,
    OpenAiChatCompletions,
    OpenAiResponses,
    AnthropicMessages,
    GoogleGemini,
}

impl ProviderKind {
    pub fn parse(input: &str) -> Result<Self, ProviderError> {
        let normalized = input.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        match normalized.as_str() {
            "mock" => Ok(Self::Mock),
            "openai_chat_completions"
            | "openai"
            | "openai_completions"
            | "openai_chat"
            | "openai_chat_completion" => Ok(Self::OpenAiChatCompletions),
            "openai_responses"
            | "openai_responses_api"
            | "responses"
            | "openai_responses_api_v1" => Ok(Self::OpenAiResponses),
            "anthropic_messages" | "anthropic" | "anthropic_message" => Ok(Self::AnthropicMessages),
            "google_gemini"
            | "gemini"
            | "google"
            | "google_generative_ai"
            | "google_generativeai" => Ok(Self::GoogleGemini),
            _ => Err(ProviderError::invalid_config(format!(
                "unknown provider kind: {input}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::OpenAiChatCompletions => "openai_chat_completions",
            Self::OpenAiResponses => "openai_responses",
            Self::AnthropicMessages => "anthropic_messages",
            Self::GoogleGemini => "google_gemini",
        }
    }

    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            Self::Mock => None,
            Self::OpenAiChatCompletions | Self::OpenAiResponses => {
                Some("https://api.openai.com/v1")
            }
            Self::AnthropicMessages => Some("https://api.anthropic.com"),
            Self::GoogleGemini => Some("https://generativelanguage.googleapis.com"),
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ProviderKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ProviderKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        ProviderKind::parse(&value).map_err(serde::de::Error::custom)
    }
}

/// A secret value whose Debug/Serialize forms never reveal the underlying bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl Serialize for SecretString {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("<redacted>")
    }
}

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self)
    }
}

/// Retry policy for transient provider failures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_initial_backoff_ms")]
    pub initial_backoff_ms: u64,
    #[serde(default = "default_max_backoff_ms")]
    pub max_backoff_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: default_max_retries(),
            initial_backoff_ms: default_initial_backoff_ms(),
            max_backoff_ms: default_max_backoff_ms(),
        }
    }
}

impl RetryPolicy {
    pub fn backoff_ms(&self, attempt: u32) -> u64 {
        let shift = attempt.min(20);
        let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
        self.initial_backoff_ms
            .saturating_mul(factor)
            .min(self.max_backoff_ms)
    }

    pub fn delay_for(&self, attempt: u32, retry_after_ms: Option<u64>) -> Duration {
        let ms = match retry_after_ms {
            Some(ms) if ms > 0 => ms.min(60_000),
            _ => self.backoff_ms(attempt),
        };
        Duration::from_millis(ms)
    }
}

/// OpenAI-compatible output-cap field spelling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiMaxTokensField {
    #[default]
    MaxTokens,
    MaxCompletionTokens,
}

/// Anthropic thinking wire style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnthropicThinkingMode {
    #[default]
    Enabled,
    Adaptive,
    Minimal,
}

/// Provider-specific compatibility switches.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompatConfig {
    #[serde(default)]
    pub openai_max_tokens_field: Option<OpenAiMaxTokensField>,
    #[serde(default)]
    pub openai_developer_role: Option<bool>,
    #[serde(default)]
    pub openai_stream_include_usage: Option<bool>,
    #[serde(default)]
    pub openai_reasoning_field: Option<String>,
    #[serde(default)]
    pub openai_tool_result_name: Option<bool>,
    #[serde(default)]
    pub openai_responses_send_stop: Option<bool>,
    #[serde(default)]
    pub anthropic_version: Option<String>,
    #[serde(default)]
    pub anthropic_beta: Vec<String>,
    #[serde(default)]
    pub anthropic_thinking_mode: Option<AnthropicThinkingMode>,
    #[serde(default)]
    pub gemini_api_version: Option<String>,
}

/// Configuration for one provider route.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    #[serde(default)]
    pub kind: ProviderKind,
    /// Explicitly opts into the deterministic MockProvider for isolated
    /// tests; real UI chat refuses a mock route otherwise.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_mock_test: bool,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing)]
    pub api_key: Option<SecretString>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_stream_idle_timeout_ms")]
    pub stream_idle_timeout_ms: u64,
    #[serde(default)]
    pub retry: RetryPolicy,
    #[serde(default)]
    pub defaults: GenerationOptions,
    #[serde(default)]
    pub compat: CompatConfig,
    #[serde(default)]
    pub extra_body: Option<Value>,
    #[serde(default)]
    pub model_capabilities: BTreeMap<String, ModelCapabilityOverride>,
    #[serde(default)]
    pub egress: EgressConfig,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            kind: ProviderKind::Mock,
            allow_mock_test: false,
            base_url: None,
            api_key_env: None,
            api_key: None,
            model: None,
            headers: BTreeMap::new(),
            timeout_ms: default_timeout_ms(),
            connect_timeout_ms: default_connect_timeout_ms(),
            stream_idle_timeout_ms: default_stream_idle_timeout_ms(),
            retry: RetryPolicy::default(),
            defaults: GenerationOptions::default(),
            compat: CompatConfig::default(),
            extra_body: None,
            model_capabilities: BTreeMap::new(),
            egress: EgressConfig::default(),
        }
    }
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("kind", &self.kind)
            .field("allow_mock_test", &self.allow_mock_test)
            .field("base_url", &self.base_url)
            .field("api_key_env", &self.api_key_env)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("model", &self.model)
            .field("headers", &redacted_headers(&self.headers))
            .field("timeout_ms", &self.timeout_ms)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("stream_idle_timeout_ms", &self.stream_idle_timeout_ms)
            .field("retry", &self.retry)
            .field("defaults", &self.defaults)
            .field("compat", &self.compat)
            .field("extra_body", &self.extra_body)
            .field("model_capabilities", &self.model_capabilities)
            .field("egress", &self.egress)
            .finish()
    }
}

impl ProviderConfig {
    pub fn validate(&self) -> Result<(), ProviderError> {
        if self.kind == ProviderKind::Mock {
            return Ok(());
        }
        let base = self.base_url_or_default()?;
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(ProviderError::invalid_config(
                "base_url must start with http:// or https://",
            ));
        }
        if base.chars().any(char::is_whitespace) {
            return Err(ProviderError::invalid_config(
                "base_url must not contain whitespace",
            ));
        }
        if self.timeout_ms == 0 || self.connect_timeout_ms == 0 || self.stream_idle_timeout_ms == 0
        {
            return Err(ProviderError::invalid_config(
                "timeouts must be greater than zero milliseconds",
            ));
        }
        Ok(())
    }

    pub fn base_url_or_default(&self) -> Result<String, ProviderError> {
        let configured = self
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let base = configured
            .or_else(|| self.kind.default_base_url().map(str::to_string))
            .ok_or_else(|| {
                ProviderError::invalid_config(format!(
                    "provider {} requires base_url",
                    self.kind.as_str()
                ))
            })?;
        Ok(base.trim_end_matches('/').to_string())
    }

    pub fn model_or_error(&self, request_model: Option<&str>) -> Result<String, ProviderError> {
        let model = request_model
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| {
                self.model
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            });
        model.ok_or_else(|| {
            ProviderError::invalid_config(format!(
                "provider {} requires a model id",
                self.kind.as_str()
            ))
        })
    }

    /// Resolve the API key from explicit config first, then the configured environment variable.
    pub fn resolve_api_key(&self) -> Result<Option<SecretString>, ProviderError> {
        if let Some(key) = &self.api_key {
            if !key.expose().trim().is_empty() {
                return Ok(Some(SecretString::new(key.expose().trim())));
            }
        }
        if let Some(env_name) = self
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            return match std::env::var(env_name) {
                Ok(value) if !value.trim().is_empty() => Ok(Some(SecretString::new(value.trim()))),
                _ => Err(ProviderError::missing_credential(
                    self.kind.as_str(),
                    Some(env_name),
                )),
            };
        }
        Ok(None)
    }

    pub fn has_auth_header(&self) -> bool {
        has_auth_header_in(&self.headers)
    }

    pub fn api_key_source(&self) -> String {
        if self.kind == ProviderKind::Mock {
            return "not_required".into();
        }
        if self
            .api_key
            .as_ref()
            .map(|key| !key.expose().trim().is_empty())
            .unwrap_or(false)
        {
            return "config".into();
        }
        if let Some(env_name) = self
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            return match std::env::var(env_name) {
                Ok(value) if !value.trim().is_empty() => format!("env:{env_name}"),
                _ => "missing".into(),
            };
        }
        if self.has_auth_header() {
            "headers".into()
        } else {
            "missing".into()
        }
    }

    pub fn has_api_key(&self) -> bool {
        if self
            .api_key
            .as_ref()
            .map(|key| !key.expose().trim().is_empty())
            .unwrap_or(false)
        {
            return true;
        }
        if let Some(env_name) = self
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            return std::env::var(env_name)
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false);
        }
        false
    }
}

pub(crate) fn has_auth_header_in(headers: &BTreeMap<String, String>) -> bool {
    headers.keys().any(|name| {
        name.eq_ignore_ascii_case("authorization")
            || name.eq_ignore_ascii_case("x-api-key")
            || name.eq_ignore_ascii_case("x-goog-api-key")
            || name.eq_ignore_ascii_case("api-key")
    })
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

pub(crate) fn redacted_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    headers
        .iter()
        .map(|(name, value)| {
            let lower = name.to_ascii_lowercase();
            let sensitive = lower.contains("authorization")
                || lower.contains("api-key")
                || lower.contains("apikey")
                || lower.contains("token")
                || lower.contains("secret")
                || lower.contains("cookie");
            let value = if sensitive {
                "<redacted>".to_string()
            } else {
                value.clone()
            };
            (name.clone(), value)
        })
        .collect()
}

fn default_timeout_ms() -> u64 {
    60_000
}

fn default_connect_timeout_ms() -> u64 {
    10_000
}

fn default_stream_idle_timeout_ms() -> u64 {
    120_000
}

fn default_max_retries() -> u32 {
    2
}

fn default_initial_backoff_ms() -> u64 {
    500
}

fn default_max_backoff_ms() -> u64 {
    8_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_kind_parses_aliases_and_rejects_unknown() {
        assert_eq!(
            ProviderKind::parse("OpenAI-Chat-Completions").unwrap(),
            ProviderKind::OpenAiChatCompletions
        );
        assert_eq!(
            ProviderKind::parse("anthropic").unwrap(),
            ProviderKind::AnthropicMessages
        );
        assert_eq!(
            ProviderKind::parse("google-generative-ai").unwrap(),
            ProviderKind::GoogleGemini
        );
        assert_eq!(
            ProviderKind::parse("responses").unwrap(),
            ProviderKind::OpenAiResponses
        );
        assert_eq!(
            ProviderKind::parse("openai-responses").unwrap(),
            ProviderKind::OpenAiResponses
        );
        assert!(ProviderKind::parse("bedrock").is_err());
    }

    #[test]
    fn debug_output_redacts_secret_fields() {
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".into(), "Bearer super-secret".into());
        headers.insert("x-custom".into(), "visible".into());
        let config = ProviderConfig {
            kind: ProviderKind::OpenAiChatCompletions,
            api_key: Some(SecretString::new("sk-secret")),
            headers,
            ..ProviderConfig::default()
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("sk-secret"));
        assert!(!debug.contains("super-secret"));
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains("visible"));
    }

    #[test]
    fn validation_allows_unselected_model_for_discovery() {
        let config = ProviderConfig {
            kind: ProviderKind::OpenAiResponses,
            ..ProviderConfig::default()
        };
        config.validate().unwrap();
        assert!(config.model_or_error(None).is_err());
        assert_eq!(config.model_or_error(Some("gpt-5")).unwrap(), "gpt-5");
    }

    #[test]
    fn env_key_resolution_reports_missing_without_leaking() {
        let env_name = format!("AGENT_MODEL_TEST_MISSING_{}", std::process::id());
        let config = ProviderConfig {
            kind: ProviderKind::AnthropicMessages,
            api_key_env: Some(env_name.clone()),
            model: Some("m".into()),
            ..ProviderConfig::default()
        };
        let error = config.resolve_api_key().unwrap_err();
        assert_eq!(
            error.code,
            crate::error::ProviderErrorCode::MissingCredential
        );
        assert!(error.message.contains(&env_name));
    }
}
