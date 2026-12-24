//! Provider-neutral model layer for `/agent/model`.
//!
//! This crate owns provider configuration, API-key resolution, the four wire
//! adapters (OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic
//! Messages and Google Gemini), blocking run/stream transport,
//! retry/timeout/cancellation semantics, structured output, tool-call
//! adaptation, and bounded model discovery with unified capability metadata.
//! It does not own UI, tool policy or agent orchestration.

mod anthropic;
mod capabilities;
mod catalog;
mod config;
mod discovery;
mod egress;
mod error;
mod gemini;
mod http;
mod mock;
mod openai;
mod openai_responses;
mod plan;
mod provider;
mod registry;
mod sse;
mod types;
mod wire;

pub use capabilities::{
    CapabilitySource, CapabilityValue, ModelCapabilities, ModelCapabilityOverride,
    ReasoningCapabilities, ThinkingBudgetRange,
};
pub use catalog::offline_catalog_entry;
pub use config::{
    AnthropicThinkingMode, CompatConfig, OpenAiMaxTokensField, ProviderConfig, ProviderKind,
    RetryPolicy, SecretString,
};
pub use discovery::{
    discover_models, DiscoverRequest, DiscoverResponse, DiscoveredModel,
    DEFAULT_DISCOVERY_MAX_MODELS, DEFAULT_DISCOVERY_MAX_PAGES, DEFAULT_DISCOVERY_TIMEOUT_MS,
};
pub use egress::{
    sha256_hex, EgressConfig, EgressCustomRule, EgressDiagnostics, EgressGateway,
    EgressMatchingConfig, EgressNormalization, EgressPolicyInfo, EgressStore, MemoryEgressStore,
    DEFAULT_EGRESS_REPLACEMENT_FORMAT, DEFAULT_EGRESS_SALT, DEFAULT_EGRESS_SESSION_SCOPE,
    EGRESS_ALGORITHM, EGRESS_BUILTIN_RULES_VERSION, EGRESS_MATCHING_VERSION,
    EGRESS_NORMALIZATION_VERSION, EGRESS_STORAGE_KEY_PREFIX, EGRESS_STORAGE_PATH,
};
pub use error::{
    classify_status, classify_text, is_content_refusal, is_context_overflow, is_quota_error,
    ProviderError, ProviderErrorCode,
};
pub use mock::MockProvider;
pub use plan::{plan_response_schema, ProviderLlmAdapter, PLAN_SYSTEM_PROMPT};
pub use provider::{build_provider, build_provider_with_store, ChatProvider, HttpProvider};
pub use registry::{ProviderListResponse, ProviderRegistry, ProviderSummary};
pub use sse::{SseEvent, SseParser};
pub use types::{
    CancelToken, ChatMessage, ChatRequest, ChatResponse, ContentBlock, FinishReason,
    GenerationOptions, ImagePart, ReasoningOptions, ResolvedGeneration, ResponseFormat, Role,
    StreamEvent, TokenUsage, ToolCall, ToolChoice, ToolDefinition,
};
pub use wire::{base64_decode, base64_encode};

use agent_contracts::{ModelRequest, ModelResponse};

/// Typed plan-completion seam consumed by `/agent/runtime`.
pub trait LlmProvider {
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError>;

    fn stream(&self, request: &ModelRequest) -> Result<Vec<String>, ProviderError> {
        let response = self.complete(request)?;
        Ok(serde_json::to_string(&response)
            .unwrap_or_default()
            .as_bytes()
            .chunks(32)
            .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
            .collect())
    }
}
