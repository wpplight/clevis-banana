use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Conversation role in the provider-neutral chat vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// One image attached to a chat message.
///
/// Only the storage metadata is serialized. Provider-bound bytes are resolved
/// from `/common/storage` by the model plugin into `data`; base64 is never
/// persisted in session messages or logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ImagePart {
    /// Storage key relative to the model plugin's `/agent/model` mount.
    #[serde(default)]
    pub key: String,
    #[serde(default = "default_image_mime")]
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// In-memory image bytes resolved from storage; never serialized.
    #[serde(skip)]
    pub data: Option<Vec<u8>>,
}

fn default_image_mime() -> String {
    "image/png".to_string()
}

impl ImagePart {
    pub fn new(key: impl Into<String>, mime: impl Into<String>, data: Vec<u8>) -> Self {
        Self {
            key: key.into(),
            mime: mime.into(),
            width: None,
            height: None,
            data: Some(data),
        }
    }

    pub fn data_uri(&self) -> Option<String> {
        let data = self.data.as_ref()?;
        Some(format!(
            "data:{};base64,{}",
            self.mime,
            crate::wire::base64_encode(data)
        ))
    }
}

/// One provider-neutral chat message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImagePart>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub reasoning_signature: Option<String>,
    #[serde(default)]
    pub is_error: Option<bool>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self::text(Role::System, content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::text(Role::User, content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::text(Role::Assistant, content)
    }

    pub fn assistant_tool_calls(content: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content,
            images: Vec::new(),
            name: None,
            tool_calls,
            tool_call_id: None,
            reasoning: None,
            reasoning_signature: None,
            is_error: None,
        }
    }

    pub fn tool(
        tool_call_id: impl Into<String>,
        name: Option<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: Some(content.into()),
            images: Vec::new(),
            name,
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
            reasoning: None,
            reasoning_signature: None,
            is_error: None,
        }
    }

    fn text(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: Some(content.into()),
            images: Vec::new(),
            name: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning: None,
            reasoning_signature: None,
            is_error: None,
        }
    }
}

/// A tool call requested by the model or replayed in assistant history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    /// Raw JSON text as produced by the provider, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments_json: Option<String>,
}

/// A tool declaration exposed to a provider.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_parameters_schema", alias = "input_schema")]
    pub parameters: Value,
    #[serde(default)]
    pub strict: Option<bool>,
}

fn default_parameters_schema() -> Value {
    serde_json::json!({"type": "object", "properties": {}})
}

/// Provider-neutral tool selection mode.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    Auto,
    None,
    Required,
    Tool(String),
}

/// Requested structured output shape.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseFormat {
    #[default]
    Text,
    JsonObject,
    JsonSchema {
        name: String,
        schema: Value,
        #[serde(default)]
        strict: Option<bool>,
        #[serde(default)]
        description: Option<String>,
    },
}

/// Reasoning/thinking controls shared across providers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReasoningOptions {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub budget_tokens: Option<u32>,
    #[serde(default)]
    pub include_thoughts: Option<bool>,
}

impl ReasoningOptions {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.effort.is_none()
            && self.budget_tokens.is_none()
            && self.include_thoughts.is_none()
    }

    pub fn merge(base: Option<&Self>, over: Option<&Self>) -> Option<Self> {
        if base.is_none() && over.is_none() {
            return None;
        }
        let base = base.cloned().unwrap_or_default();
        let over = over.cloned().unwrap_or_default();
        let merged = Self {
            enabled: over.enabled.or(base.enabled),
            effort: over.effort.or(base.effort),
            budget_tokens: over.budget_tokens.or(base.budget_tokens),
            include_thoughts: over.include_thoughts.or(base.include_thoughts),
        };
        if merged.is_empty() {
            None
        } else {
            Some(merged)
        }
    }
}

/// Provider defaults applied when a request leaves a knob unset.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GenerationOptions {
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub top_p: Option<f64>,
    #[serde(default)]
    pub top_k: Option<u32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub stop: Vec<String>,
    #[serde(default)]
    pub reasoning: Option<ReasoningOptions>,
}

impl GenerationOptions {
    pub fn resolve(&self, request: &ChatRequest) -> ResolvedGeneration {
        ResolvedGeneration {
            temperature: request.temperature.or(self.temperature),
            top_p: request.top_p.or(self.top_p),
            top_k: request.top_k.or(self.top_k),
            max_tokens: request.max_tokens.or(self.max_tokens),
            stop: if request.stop.is_empty() {
                self.stop.clone()
            } else {
                request.stop.clone()
            },
            reasoning: ReasoningOptions::merge(self.reasoning.as_ref(), request.reasoning.as_ref()),
        }
    }
}

/// Fully merged generation settings for one provider attempt.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedGeneration {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u32>,
    pub max_tokens: Option<u32>,
    pub stop: Vec<String>,
    pub reasoning: Option<ReasoningOptions>,
}

/// A provider-neutral chat completion request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Optional provider route name in a configured registry.
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub tools: Vec<ToolDefinition>,
    #[serde(default)]
    pub tool_choice: Option<ToolChoice>,
    #[serde(default)]
    pub response_format: Option<ResponseFormat>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub top_p: Option<f64>,
    #[serde(default)]
    pub top_k: Option<u32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub stop: Vec<String>,
    #[serde(default)]
    pub reasoning: Option<ReasoningOptions>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_body: Option<Value>,
    /// Optional runtime session scope for callers; never sent to providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Optional preset scope for callers; never sent to providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<agent_contracts::AgentPreset>,
}

/// How a response stopped.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    #[default]
    Stop,
    ToolCalls,
    MaxTokens,
    ContentFilter,
    Aborted,
    Unknown,
}

/// Token accounting with disjoint uncached/cached input counts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
}

impl TokenUsage {
    pub fn total(&self) -> u64 {
        self.total_tokens.unwrap_or(
            self.input_tokens
                + self.output_tokens
                + self.cache_read_tokens
                + self.cache_write_tokens,
        )
    }

    pub fn is_zero(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_write_tokens == 0
            && self.reasoning_tokens == 0
            && self.total_tokens.unwrap_or(0) == 0
    }
}

/// Ordered response content block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
        arguments_json: String,
    },
}

/// Aggregated provider response shared by non-streaming and streaming calls.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatResponse {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub finish_reason: FinishReason,
    #[serde(default)]
    pub usage: TokenUsage,
    #[serde(default)]
    pub blocks: Vec<ContentBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_finish_reason: Option<String>,
}

impl ChatResponse {
    pub fn from_blocks(
        id: Option<String>,
        model: Option<String>,
        blocks: Vec<ContentBlock>,
        finish_reason: FinishReason,
        raw_finish_reason: Option<String>,
        usage: TokenUsage,
    ) -> Self {
        let mut content = String::new();
        let mut reasoning = String::new();
        let mut tool_calls = Vec::new();
        for block in &blocks {
            match block {
                ContentBlock::Text { text } => content.push_str(text),
                ContentBlock::Reasoning { text, .. } => reasoning.push_str(text),
                ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                    arguments_json,
                } => tool_calls.push(ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                    arguments_json: Some(arguments_json.clone()),
                }),
            }
        }
        Self {
            id,
            model,
            content,
            reasoning: if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            },
            tool_calls,
            finish_reason,
            usage,
            blocks,
            raw_finish_reason,
        }
    }

    pub fn has_tool_calls(&self) -> bool {
        !self.tool_calls.is_empty()
    }
}

/// Incremental event yielded while consuming a streaming provider response.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    TextDelta {
        index: usize,
        text: String,
    },
    ReasoningDelta {
        index: usize,
        text: String,
    },
    ToolCallDelta {
        index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        arguments_delta: String,
    },
    Usage {
        usage: TokenUsage,
    },
    Finish {
        finish_reason: FinishReason,
        usage: TokenUsage,
        response: ChatResponse,
    },
}

/// Cooperative cancellation token checked before requests and between stream chunks.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}
