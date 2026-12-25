use super::*;
use clevis_ui::ActionCallbackRequest;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub(super) const MODEL_STREAM_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ModelSelectionView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ModelUsageView {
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ModelStreamToolCall {
    #[serde(default)]
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct ModelStreamView {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub sequence: u64,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub provider_kind: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub usage: ModelUsageView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ModelStreamToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ChatErrorView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ModelProviderView {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub has_api_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_source: Option<String>,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub allow_mock_test: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ModelDiscoveredView {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_supported: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ModelTestResultView {
    pub ok: bool,
    pub provider: String,
    pub latency_ms: u64,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ModelDraft {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub api_key_env: String,
    pub model: String,
    pub headers_json: String,
    pub effort: String,
    pub api_key: Option<String>,
}

impl ModelDraft {
    pub(super) fn new_provider() -> Self {
        Self {
            kind: "openai_chat_completions".into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ModelUiState {
    pub loaded: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub source: String,
    pub persisted: bool,
    pub explicit_mock_test: bool,
    pub config_doc: Value,
    pub default_provider: Option<String>,
    pub providers: Vec<ModelProviderView>,
    pub discovered: Vec<ModelDiscoveredView>,
    pub discovered_provider: Option<String>,
    pub discover_error: Option<String>,
    pub discover_notice: Option<String>,
    pub menu_open: bool,
    pub menu_search: String,
    /// Level-two model selector: the provider/model whose effort levels are
    /// being chosen before the selection is applied.
    pub menu_effort_model: Option<String>,
    pub menu_info_model: Option<String>,
    pub panel_open: bool,
    pub editing: Option<String>,
    pub draft: ModelDraft,
    pub test_result: Option<ModelTestResultView>,
    pub api_key_clear_toggle: bool,
    pub last_stream_poll: Option<Instant>,
    pub last_stream_poll_error: Option<String>,
}

pub(super) fn invoke_model(
    shared: &Shared,
    method: &str,
    payload: &Value,
) -> Result<Value, RpcError> {
    let bytes =
        serde_json::to_vec(payload).map_err(|error| RpcError::new("ENCODE", error.to_string()))?;
    let reply = shared
        .host
        .invoke(rpc::imports::agent_model::PATH, method, bytes)?;
    serde_json::from_slice(&reply).map_err(|error| RpcError::new("BAD_RESPONSE", error.to_string()))
}

fn apply_model_snapshot(model: &mut ModelUiState, providers: &Value, config: &Value) {
    model.providers = providers
        .get("providers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| serde_json::from_value::<ModelProviderView>(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    model.default_provider = providers
        .get("default_provider")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            config
                .get("config")
                .and_then(|doc| doc.get("default"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    model.source = config
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    model.persisted = config
        .get("persisted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    model.explicit_mock_test = config
        .get("explicit_mock_test")
        .and_then(Value::as_bool)
        .or_else(|| {
            model
                .providers
                .iter()
                .find(|provider| provider.default)
                .map(|provider| provider.allow_mock_test)
        })
        .unwrap_or(false);
    model.config_doc = config.get("config").cloned().unwrap_or_else(|| json!({}));
    if model.default_provider.is_none() {
        model.default_provider = model
            .providers
            .iter()
            .find(|provider| provider.default)
            .map(|provider| provider.name.clone());
    }
    model.loaded = true;
}

pub(super) fn refresh_model_state(shared: &Shared) {
    let providers = invoke_model(shared, rpc::imports::agent_model::PROVIDERS, &json!({}));
    let config = invoke_model(shared, rpc::imports::agent_model::CONFIG_GET, &json!({}));
    let mut ui = shared.lock_ui();
    match (providers, config) {
        (Ok(providers), Ok(config)) => {
            apply_model_snapshot(&mut ui.model, &providers, &config);
            if ui.model.editing.is_none() {
                let active = ui.active_session_id.clone();
                let (editing, draft) = initial_editing(&ui, &active);
                ui.model.editing = editing;
                ui.model.draft = draft;
            }
            let transport_error = ui
                .model
                .error
                .as_deref()
                .map(|error| {
                    error.starts_with("UNAVAILABLE")
                        || error.starts_with("PERMISSION_DENIED")
                        || error.starts_with("BAD_RESPONSE")
                })
                .unwrap_or(true);
            if transport_error {
                ui.model.error = None;
            }
        }
        (Err(error), _) | (_, Err(error)) => {
            ui.model.loaded = true;
            ui.model.error = Some(format!("{}: {}", error.code, error.message));
        }
    }
}

fn fetch_stream_state_inner(
    shared: &Shared,
    session_id: &str,
) -> Result<Option<ModelStreamView>, String> {
    let payload = serde_json::to_vec(&json!({"session_id": session_id}))
        .map_err(|error| error.to_string())?;
    let reply = shared
        .host
        .invoke(
            rpc::imports::ui_agent_banana_state::PATH,
            rpc::imports::ui_agent_banana_state::STREAM_STATE,
            payload,
        )
        .map_err(|error| format!("{}: {}", error.code, error.message))?;
    let value: Value =
        serde_json::from_slice(&reply).map_err(|error| format!("BAD_RESPONSE: {error}"))?;
    let state = value
        .get("state")
        .cloned()
        .ok_or_else(|| "BAD_RESPONSE: missing state".to_string())?;
    if state.is_null() {
        return Ok(None);
    }
    serde_json::from_value(state)
        .map(Some)
        .map_err(|error| format!("BAD_RESPONSE: deserialize stream state: {error}"))
}

pub(super) fn fetch_stream_state(shared: &Shared, session_id: &str) -> Option<ModelStreamView> {
    fetch_stream_state_inner(shared, session_id).ok().flatten()
}

pub(super) fn poll_streams(shared: &Shared) {
    let now = Instant::now();
    let running: Vec<String> = {
        let mut ui = shared.lock_ui();
        if let Some(last) = ui.model.last_stream_poll {
            if now.duration_since(last) < MODEL_STREAM_POLL_INTERVAL {
                return;
            }
        }
        ui.model.last_stream_poll = Some(now);
        ui.chats
            .iter()
            .filter(|(_, chat)| matches!(chat.status.as_str(), "running" | "stopping"))
            .map(|(session_id, _)| session_id.clone())
            .collect()
    };
    for session_id in running {
        match fetch_stream_state_inner(shared, &session_id) {
            Ok(state) => {
                let mut ui = shared.lock_ui();
                ui.model.last_stream_poll_error = None;
                if let Some(chat) = ui.chats.get_mut(&session_id) {
                    if matches!(chat.status.as_str(), "running" | "stopping") {
                        chat.model_stream = state;
                    }
                }
            }
            Err(error) => {
                shared.lock_ui().model.last_stream_poll_error = Some(error);
            }
        }
    }
}

fn provider_kind_label(kind: &str) -> &str {
    match kind {
        "openai_chat_completions" => "openai",
        "openai_responses" => "responses",
        "anthropic_messages" => "anthropic",
        "google_gemini" => "gemini",
        other => other,
    }
}

pub(super) fn provider_is_configured(provider: &ModelProviderView) -> bool {
    provider.kind != "mock" || provider.allow_mock_test
}

fn provider_default_effort(ui: &UiState, provider_name: &str) -> Option<String> {
    ui.model
        .config_doc
        .get("providers")
        .and_then(|providers| providers.get(provider_name))
        .and_then(|provider| {
            provider
                .pointer("/defaults/reasoning/effort")
                .and_then(Value::as_str)
                .or_else(|| provider.get("default_effort").and_then(Value::as_str))
        })
        .map(str::to_string)
        .filter(|effort| !effort.trim().is_empty())
}

pub(super) fn effective_selection(ui: &UiState, session_id: &str) -> ModelSelectionView {
    let explicit = ui
        .model_selections
        .get(session_id)
        .cloned()
        .unwrap_or_default();
    let provider = explicit
        .provider
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| ui.model.default_provider.clone())
        .or_else(|| {
            ui.model
                .providers
                .iter()
                .find(|provider| provider_is_configured(provider))
                .map(|provider| provider.name.clone())
        });
    let summary = provider.as_deref().and_then(|name| {
        ui.model
            .providers
            .iter()
            .find(|provider| provider.name == name)
    });
    let model = explicit
        .model
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| summary.and_then(|provider| provider.model.clone()))
        .or_else(|| {
            provider
                .as_deref()
                .and_then(|name| {
                    ui.model
                        .config_doc
                        .get("providers")
                        .and_then(|p| p.get(name))
                })
                .and_then(|config| config.get("model"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let effort = explicit
        .effort
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            provider
                .as_deref()
                .and_then(|name| provider_default_effort(ui, name))
        });
    ModelSelectionView {
        provider: provider.filter(|value| !value.trim().is_empty()),
        model: model.filter(|value| !value.trim().is_empty()),
        effort: effort.filter(|value| !value.trim().is_empty()),
    }
}

/// Splits the model selector display into the primary provider/model label
/// and an optional reasoning-effort detail. Both come from real selection
/// data; the renderer draws the chevron and handles ellipsis.
pub(super) fn selector_parts(ui: &UiState, session_id: &str) -> (String, Option<String>) {
    let selection = effective_selection(ui, session_id);
    let Some(provider_name) = selection.provider.as_deref() else {
        return ("模型未配置".into(), None);
    };
    let summary = ui
        .model
        .providers
        .iter()
        .find(|provider| provider.name == provider_name);
    if let Some(provider) = summary {
        if provider.kind == "mock" && !provider.allow_mock_test {
            return ("模型未配置".into(), None);
        }
    }
    let provider_label = if provider_name == "default" {
        summary
            .map(|provider| provider_kind_label(&provider.kind).to_string())
            .unwrap_or_else(|| "default".into())
    } else {
        provider_name.to_string()
    };
    let model_label = selection
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("no model");
    let primary = truncate_bytes(&format!("{provider_label}/{model_label}"), 120);
    let detail = selection
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| truncate_bytes(value, 40));
    (primary, detail)
}

pub(super) fn selector_label(ui: &UiState, session_id: &str) -> String {
    let (primary, detail) = selector_parts(ui, session_id);
    match detail {
        Some(detail) => format!("{primary} · {detail}"),
        None => primary,
    }
}

/// Vision capability for the current session model when it is known from
/// real catalog/discovery metadata. Unknown capabilities stay `None`.
pub(super) fn vision_support(ui: &UiState, selection: &ModelSelectionView) -> Option<bool> {
    let provider_name = selection.provider.as_deref()?;
    let provider = ui
        .model
        .providers
        .iter()
        .find(|provider| provider.name == provider_name)?;
    if provider.kind == "mock" {
        return Some(false);
    }
    if ui.model.discovered_provider.as_deref() == Some(provider_name) {
        let model = selection.model.as_deref()?;
        if let Some(item) = ui.model.discovered.iter().find(|item| item.id == model) {
            return item.vision;
        }
    }
    None
}

pub(super) fn check_images_ready(shared: &Shared, session_id: &str) -> Option<ChatErrorView> {
    let ui = shared.lock_ui();
    let has_images = ui
        .chats
        .get(session_id)
        .map(|chat| !chat.pending_images.is_empty())
        .unwrap_or(false);
    if !has_images {
        return None;
    }
    let selection = effective_selection(&ui, session_id);
    if vision_support(&ui, &selection) == Some(false) {
        let provider = selection.provider.as_deref().unwrap_or("default");
        let model = selection.model.as_deref().unwrap_or("unknown");
        return Some(ChatErrorView {
            code: "MODEL_NO_VISION".into(),
            message: format!(
                "Selected model {provider}/{model} does not support image input. Pick a vision-capable model in the model selector, or configure one in Models settings."
            ),
            tool: None,
        });
    }
    None
}

/// Real effort granularity for the selected model. Returns an empty list
/// when the catalog has no reasoning-effort metadata (nothing is fabricated).
pub(super) fn effort_levels(ui: &UiState, selection: &ModelSelectionView) -> Vec<String> {
    let Some(model) = selection.model.as_deref() else {
        return Vec::new();
    };
    ui.model
        .discovered
        .iter()
        .find(|item| item.id == model)
        .map(|item| item.efforts.clone())
        .unwrap_or_default()
}

pub(super) fn check_model_ready(shared: &Shared, session_id: &str) -> Option<ChatErrorView> {
    let ui = shared.lock_ui();
    if let Some(error) = &ui.model.error {
        return Some(ChatErrorView {
            code: "MODEL_UNAVAILABLE".into(),
            message: truncate_bytes(error, 600),
            tool: None,
        });
    }
    let selection = effective_selection(&ui, session_id);
    let provider_name = selection.provider.as_deref();
    let summary = provider_name
        .and_then(|name| {
            ui.model
                .providers
                .iter()
                .find(|provider| provider.name == name)
        })
        .or_else(|| ui.model.providers.iter().find(|provider| provider.default));
    match summary {
        None => Some(ChatErrorView {
            code: "MODEL_NOT_CONFIGURED".into(),
            message: "No real model provider is configured. Open the model selector and choose Model settings to add provider, base URL, API key and model.".into(),
            tool: None,
        }),
        Some(provider) if provider.kind == "mock" && !provider.allow_mock_test => {
            Some(ChatErrorView {
                code: "MODEL_NOT_CONFIGURED".into(),
                message: "The default model route is the deterministic mock provider. Open the model selector and choose Model settings to configure a real provider.".into(),
                tool: None,
            })
        }
        Some(_) => None,
    }
}

fn draft_from_provider(ui: &UiState, name: &str) -> ModelDraft {
    let config = ui
        .model
        .config_doc
        .get("providers")
        .and_then(|providers| providers.get(name));
    let text = |key: &str| -> String {
        config
            .and_then(|value| value.get(key))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let effort = config
        .and_then(|value| value.pointer("/defaults/reasoning/effort"))
        .and_then(Value::as_str)
        .or_else(|| {
            config
                .and_then(|value| value.get("default_effort"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .to_string();
    ModelDraft {
        name: name.to_string(),
        kind: {
            let kind = text("kind");
            if kind.is_empty() {
                "openai_chat_completions".into()
            } else {
                kind
            }
        },
        base_url: text("base_url"),
        api_key_env: text("api_key_env"),
        model: text("model"),
        headers_json: String::new(),
        effort,
        api_key: None,
    }
}

fn initial_editing(ui: &UiState, session_id: &str) -> (Option<String>, ModelDraft) {
    let configured_names: Vec<String> = ui
        .model
        .config_doc
        .get("providers")
        .and_then(Value::as_object)
        .map(|providers| providers.keys().cloned().collect())
        .unwrap_or_default();
    let selection = effective_selection(ui, session_id);
    let mut candidate = selection.provider.clone();
    if !candidate
        .as_deref()
        .map(|name| configured_names.iter().any(|existing| existing == name))
        .unwrap_or(false)
    {
        candidate = ui
            .model
            .providers
            .iter()
            .find(|provider| provider_is_configured(provider))
            .map(|provider| provider.name.clone())
            .or_else(|| configured_names.first().cloned());
    }
    match candidate {
        Some(name) => (Some(name.clone()), draft_from_provider(ui, &name)),
        None => (Some(String::new()), ModelDraft::new_provider()),
    }
}

fn parse_headers_json(text: &str) -> Result<Option<Value>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: Value =
        serde_json::from_str(trimmed).map_err(|error| format!("headers JSON: {error}"))?;
    let Some(map) = value.as_object() else {
        return Err("headers must be a JSON object of strings".into());
    };
    for (name, value) in map {
        if name.trim().is_empty() || !value.is_string() {
            return Err("headers must be a JSON object of string values".into());
        }
    }
    Ok(Some(value))
}

fn handle_model_draft(shared: &Shared, request: &ActionCallbackRequest) -> Result<Value, RpcError> {
    let field = request
        .payload
        .as_ref()
        .and_then(|payload| payload.get("field"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| request.node_id.rsplit('.').next().map(str::to_string))
        .unwrap_or_default();
    let value = request
        .value
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut ui = shared.lock_ui();
    match field.as_str() {
        "name" => ui.model.draft.name = value,
        "base_url" => ui.model.draft.base_url = value,
        "api_key_env" => ui.model.draft.api_key_env = value,
        "model" => ui.model.draft.model = value,
        "headers" => ui.model.draft.headers_json = value,
        "api_key" => {
            if value.trim().is_empty() {
                ui.model.draft.api_key = None;
            } else {
                ui.model.draft.api_key = Some(value.trim().to_string());
            }
            ui.model.api_key_clear_toggle = !ui.model.api_key_clear_toggle;
        }
        _ => {}
    }
    Ok(json!({"draft": true, "field": field}))
}

fn handle_model_discover(
    shared: &Shared,
    request: &ActionCallbackRequest,
) -> Result<Value, RpcError> {
    let payload_hint = request.payload.clone().unwrap_or(Value::Null);
    let menu_provider = payload_hint
        .get("provider")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (discover_payload, provider_key) = {
        let ui = shared.lock_ui();
        if ui.model.panel_open || request.surface_id == MODELS_SURFACE_ID {
            let draft = ui.model.draft.clone();
            let mut payload = json!({
                "protocol": if draft.kind.trim().is_empty() { "openai_chat_completions" } else { draft.kind.trim() },
            });
            if !draft.base_url.trim().is_empty() {
                payload["base_url"] = json!(draft.base_url.trim());
            }
            if !draft.api_key_env.trim().is_empty() {
                payload["api_key_env"] = json!(draft.api_key_env.trim());
            }
            if let Some(key) = draft.api_key.as_deref() {
                if !key.trim().is_empty() {
                    payload["api_key"] = json!(key.trim());
                }
            }
            if let Some(editing) = ui
                .model
                .editing
                .as_deref()
                .filter(|name| !name.trim().is_empty())
            {
                payload["provider"] = json!(editing.trim());
            }
            if let Ok(Some(headers)) = parse_headers_json(&draft.headers_json) {
                payload["headers"] = headers;
            }
            let key = if !draft.name.trim().is_empty() {
                Some(draft.name.trim().to_string())
            } else {
                ui.model.editing.clone()
            };
            (payload, key)
        } else {
            let active = ui.active_session_id.clone();
            let selection = effective_selection(&ui, &active);
            let provider = menu_provider.or(selection.provider.clone());
            match provider {
                Some(provider) => (json!({"provider": provider}), Some(provider)),
                None => {
                    drop(ui);
                    let mut ui = shared.lock_ui();
                    ui.model.discover_error = Some("Select or configure a provider first".into());
                    return Ok(
                        json!({"ok": false, "error": "Select or configure a provider first"}),
                    );
                }
            }
        }
    };
    let result = invoke_model(
        shared,
        rpc::imports::agent_model::DISCOVER,
        &discover_payload,
    );
    match result {
        Ok(response) => {
            let models: Vec<ModelDiscoveredView> = response
                .get("models")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            let id = item.get("id").and_then(Value::as_str)?.to_string();
                            let display_name = item
                                .get("display_name")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            let efforts = item
                                .pointer("/capabilities/reasoning/efforts/value")
                                .and_then(Value::as_array)
                                .map(|levels| {
                                    levels
                                        .iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_string)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let reasoning_supported = item
                                .pointer("/capabilities/reasoning/supported/value")
                                .and_then(Value::as_bool);
                            let vision = item
                                .pointer("/capabilities/vision/value")
                                .and_then(Value::as_bool);
                            Some(ModelDiscoveredView {
                                id,
                                display_name,
                                efforts,
                                reasoning_supported,
                                vision,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let warnings: Vec<String> = response
                .get("warnings")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let count = models.len();
            let mut ui = shared.lock_ui();
            ui.model.discovered = models;
            ui.model.discovered_provider = provider_key;
            ui.model.discover_error = None;
            ui.model.discover_notice = Some(if warnings.is_empty() {
                format!("Discovered {count} models")
            } else {
                format!("Discovered {count} models ({})", warnings.join("; "))
            });
            Ok(json!({"ok": true, "count": count, "warnings": warnings}))
        }
        Err(error) => {
            let message = format!("{}: {}", error.code, error.message);
            let mut ui = shared.lock_ui();
            ui.model.discovered.clear();
            ui.model.discovered_provider = None;
            ui.model.discover_error = Some(truncate_bytes(&message, 600));
            ui.model.discover_notice = None;
            Ok(json!({"ok": false, "error": truncate_bytes(&message, 600)}))
        }
    }
}

fn handle_model_save(shared: &Shared, _request: &ActionCallbackRequest) -> Result<Value, RpcError> {
    let (name, config_doc, draft, active_session) = {
        let ui = shared.lock_ui();
        let draft = ui.model.draft.clone();
        let name = draft.name.trim().to_string();
        if name.is_empty() {
            drop(ui);
            let mut ui = shared.lock_ui();
            ui.model.error = Some("Provider id must not be empty".into());
            ui.model.notice = None;
            return Ok(json!({"ok": false, "error": "Provider id must not be empty"}));
        }
        let headers = match parse_headers_json(&draft.headers_json) {
            Ok(headers) => headers,
            Err(message) => {
                drop(ui);
                let mut ui = shared.lock_ui();
                ui.model.error = Some(message.clone());
                ui.model.notice = None;
                return Ok(json!({"ok": false, "error": message}));
            }
        };
        let mut document = ui.model.config_doc.clone();
        if !document.is_object() {
            document = json!({});
        }
        let map = document.as_object_mut().unwrap();
        let providers = map
            .entry("providers".to_string())
            .or_insert_with(|| json!({}));
        if !providers.is_object() {
            *providers = json!({});
        }
        let provider_map = providers.as_object_mut().unwrap();
        let mut provider = provider_map
            .get(&name)
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !provider.is_object() {
            provider = json!({});
        }
        {
            let object = provider.as_object_mut().unwrap();
            object.insert(
                "kind".into(),
                json!(if draft.kind.trim().is_empty() {
                    "openai_chat_completions"
                } else {
                    draft.kind.trim()
                }),
            );
            object.insert(
                "base_url".into(),
                if draft.base_url.trim().is_empty() {
                    Value::Null
                } else {
                    json!(draft.base_url.trim())
                },
            );
            object.insert(
                "api_key_env".into(),
                if draft.api_key_env.trim().is_empty() {
                    Value::Null
                } else {
                    json!(draft.api_key_env.trim())
                },
            );
            object.insert(
                "model".into(),
                if draft.model.trim().is_empty() {
                    Value::Null
                } else {
                    json!(draft.model.trim())
                },
            );
            if let Some(headers) = headers {
                object.insert("headers".into(), headers);
            }
            if let Some(key) = draft.api_key.as_deref() {
                if !key.trim().is_empty() {
                    object.insert("api_key".into(), json!(key.trim()));
                }
            }
            let mut defaults = object
                .get("defaults")
                .cloned()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            let defaults_map = defaults.as_object_mut().unwrap();
            if draft.effort.trim().is_empty() {
                if let Some(reasoning) = defaults_map
                    .get_mut("reasoning")
                    .and_then(Value::as_object_mut)
                {
                    reasoning.remove("effort");
                }
            } else {
                let reasoning = defaults_map
                    .entry("reasoning".to_string())
                    .or_insert_with(|| json!({}));
                if !reasoning.is_object() {
                    *reasoning = json!({});
                }
                reasoning
                    .as_object_mut()
                    .unwrap()
                    .insert("effort".into(), json!(draft.effort.trim()));
            }
            object.insert("defaults".into(), defaults);
        }
        provider_map.insert(name.clone(), provider);
        map.insert("default".into(), json!(name));
        let active_session = ui.active_session_id.clone();
        (name, document, draft, active_session)
    };
    let result = invoke_model(
        shared,
        rpc::imports::agent_model::CONFIG_SET,
        &json!({"config": config_doc}),
    );
    match result {
        Ok(_) => {
            let providers = invoke_model(shared, rpc::imports::agent_model::PROVIDERS, &json!({}));
            let config = invoke_model(shared, rpc::imports::agent_model::CONFIG_GET, &json!({}));
            let mut ui = shared.lock_ui();
            if let (Ok(providers), Ok(config)) = (providers, config) {
                apply_model_snapshot(&mut ui.model, &providers, &config);
            }
            ui.model.error = None;
            ui.model.notice = Some(format!("Saved provider {name}"));
            ui.model.editing = Some(name.clone());
            ui.model.draft.api_key = None;
            ui.model.api_key_clear_toggle = !ui.model.api_key_clear_toggle;
            ui.model.draft.headers_json.clear();
            let effort = if draft.effort.trim().is_empty() {
                None
            } else {
                Some(draft.effort.trim().to_string())
            };
            let model = if draft.model.trim().is_empty() {
                None
            } else {
                Some(draft.model.trim().to_string())
            };
            if !active_session.is_empty() {
                let selection = ModelSelectionView {
                    provider: Some(name.clone()),
                    model,
                    effort,
                };
                ui.model_selections
                    .insert(active_session.clone(), selection.clone());
            }
            Ok(
                json!({"ok": true, "provider": name, "selection": effective_selection(&ui, &active_session)}),
            )
        }
        Err(error) => {
            let message = format!("{}: {}", error.code, error.message);
            let mut ui = shared.lock_ui();
            ui.model.error = Some(truncate_bytes(&message, 800));
            ui.model.notice = None;
            Ok(json!({"ok": false, "error": truncate_bytes(&message, 800)}))
        }
    }
}

pub(super) fn handle_action(
    shared: &Shared,
    request: &ActionCallbackRequest,
    action: &str,
) -> Result<Value, RpcError> {
    match action {
        "model.menu.toggle" => {
            let mut ui = shared.lock_ui();
            ui.model.menu_open = !ui.model.menu_open;
            if ui.model.menu_open {
                ui.model.menu_search.clear();
                ui.model.menu_effort_model = None;
                ui.model.menu_info_model = None;
            } else {
                ui.model.menu_effort_model = None;
                ui.model.menu_search.clear();
            }
            Ok(json!({"menu_open": ui.model.menu_open}))
        }
        "model.menu.close" => {
            let mut ui = shared.lock_ui();
            ui.model.menu_open = false;
            ui.model.menu_search.clear();
            ui.model.menu_effort_model = None;
            ui.model.menu_info_model = None;
            Ok(json!({"menu_open": false}))
        }
        "model.menu.search" => {
            let text = match &request.value {
                Some(Value::String(text)) => text.clone(),
                _ => String::new(),
            };
            let mut ui = shared.lock_ui();
            ui.model.menu_search = truncate_bytes(text.trim(), 80);
            Ok(json!({"search": ui.model.menu_search}))
        }
        "model.menu.pick_model" => {
            let provider = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("provider"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let model = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("model"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if model.is_empty() {
                return Ok(json!({"ok": false, "error": "missing model"}));
            }
            let mut ui = shared.lock_ui();
            let session_id = ui.active_session_id.clone();
            if session_id.is_empty() {
                return Ok(json!({"ok": false, "error": "no active session"}));
            }
            let mut selection = effective_selection(&ui, &session_id);
            if !provider.is_empty() {
                selection.provider = Some(provider);
            }
            selection.model = Some(model.clone());
            selection.effort = None;
            ui.model_selections
                .insert(session_id.clone(), selection.clone());
            ui.model.menu_open = true;
            ui.model.menu_effort_model = Some(model.clone());
            ui.model.menu_info_model = None;
            Ok(
                json!({"ok": true, "model": model, "selection": effective_selection(&ui, &session_id)}),
            )
        }
        "model.menu.back" => {
            let mut ui = shared.lock_ui();
            ui.model.menu_effort_model = None;
            Ok(json!({"ok": true}))
        }
        "model.menu.info" => {
            let model = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("model"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut ui = shared.lock_ui();
            if ui.model.menu_info_model.as_deref() == Some(model.as_str()) {
                ui.model.menu_info_model = None;
            } else if !model.is_empty() {
                ui.model.menu_info_model = Some(model);
            }
            Ok(json!({"info": ui.model.menu_info_model}))
        }
        "model.delete_provider" => {
            let provider = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("provider"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if provider.is_empty() {
                return Ok(json!({"ok": false, "error": "missing provider"}));
            }
            let config_doc = {
                let ui = shared.lock_ui();
                let mut document = ui.model.config_doc.clone();
                let current_default = document
                    .get("default")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let (removed, empty, next) = {
                    let Some(providers) =
                        document.get_mut("providers").and_then(Value::as_object_mut)
                    else {
                        return Ok(json!({"ok": false, "error": "no provider configuration"}));
                    };
                    let removed = providers.remove(&provider).is_some();
                    (
                        removed,
                        providers.is_empty(),
                        providers.keys().next().cloned(),
                    )
                };
                if !removed {
                    return Ok(
                        json!({"ok": false, "error": format!("unknown provider {provider}")}),
                    );
                }
                if empty {
                    return Ok(json!({"ok": false, "error": "at least one provider must remain"}));
                }
                if current_default.as_deref() == Some(provider.as_str()) {
                    if let Some(next) = next {
                        document["default"] = json!(next);
                    }
                }
                document
            };
            match invoke_model(
                shared,
                rpc::imports::agent_model::CONFIG_SET,
                &json!({"config": config_doc}),
            ) {
                Ok(_) => {
                    refresh_model_state(shared);
                    let mut ui = shared.lock_ui();
                    if ui.model.editing.as_deref() == Some(provider.as_str()) {
                        ui.model.editing = None;
                        ui.model.draft = ModelDraft::default();
                    }
                    let names: Vec<String> = ui
                        .model
                        .config_doc
                        .get("providers")
                        .and_then(Value::as_object)
                        .map(|providers| providers.keys().cloned().collect())
                        .unwrap_or_default();
                    if ui
                        .model
                        .editing
                        .as_deref()
                        .map(str::is_empty)
                        .unwrap_or(false)
                    {
                        if let Some(first) = names.first() {
                            let draft = draft_from_provider(&ui, first);
                            ui.model.editing = Some(first.clone());
                            ui.model.draft = draft;
                        }
                    }
                    ui.model.error = None;
                    ui.model.notice = Some(format!("Deleted provider {provider}"));
                    Ok(json!({"ok": true, "deleted": provider}))
                }
                Err(error) => {
                    let message = format!("{}: {}", error.code, error.message);
                    let mut ui = shared.lock_ui();
                    ui.model.error = Some(truncate_bytes(&message, 600));
                    ui.model.notice = None;
                    Ok(json!({"ok": false, "error": truncate_bytes(&message, 600)}))
                }
            }
        }
        "model.redaction.toggle" => {
            let provider = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("provider"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let (provider, mut document, enabled) = {
                let ui = shared.lock_ui();
                let provider = if provider.is_empty() {
                    ui.model.editing.clone().unwrap_or_default()
                } else {
                    provider
                };
                if provider.is_empty() {
                    return Ok(json!({"ok": false, "error": "select a provider first"}));
                }
                let document = ui.model.config_doc.clone();
                let current = document
                    .get("providers")
                    .and_then(|providers| providers.get(&provider))
                    .and_then(|provider| {
                        provider
                            .get("redaction_enabled")
                            .and_then(Value::as_bool)
                            .or_else(|| {
                                provider
                                    .get("egress")
                                    .and_then(|egress| egress.get("enabled"))
                                    .and_then(Value::as_bool)
                            })
                    })
                    .unwrap_or(false);
                (provider, document, !current)
            };
            {
                let mut doc = document.clone();
                let Some(map) = doc.as_object_mut() else {
                    return Ok(json!({"ok": false, "error": "invalid configuration"}));
                };
                let providers = map
                    .entry("providers".to_string())
                    .or_insert_with(|| json!({}));
                if !providers.is_object() {
                    *providers = json!({});
                }
                let provider_map = providers.as_object_mut().unwrap();
                let provider_entry = provider_map
                    .entry(provider.clone())
                    .or_insert_with(|| json!({}));
                if !provider_entry.is_object() {
                    *provider_entry = json!({});
                }
                let egress = provider_entry
                    .as_object_mut()
                    .unwrap()
                    .entry("egress".to_string())
                    .or_insert_with(|| json!({}));
                if !egress.is_object() {
                    *egress = json!({});
                }
                egress
                    .as_object_mut()
                    .unwrap()
                    .insert("enabled".into(), json!(enabled));
                document = doc;
            }
            match invoke_model(
                shared,
                rpc::imports::agent_model::CONFIG_SET,
                &json!({"config": document}),
            ) {
                Ok(_) => {
                    refresh_model_state(shared);
                    let mut ui = shared.lock_ui();
                    ui.model.error = None;
                    ui.model.notice = Some(format!(
                        "Outbound redaction {} for {provider}",
                        if enabled { "enabled" } else { "disabled" }
                    ));
                    Ok(json!({"ok": true, "redaction_enabled": enabled}))
                }
                Err(error) => {
                    let message = format!("{}: {}", error.code, error.message);
                    let mut ui = shared.lock_ui();
                    ui.model.error = Some(truncate_bytes(&message, 600));
                    ui.model.notice = None;
                    Ok(json!({"ok": false, "error": truncate_bytes(&message, 600)}))
                }
            }
        }
        "model.test" => {
            let provider = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("provider"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let model = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("model"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let result = invoke_model(
                shared,
                rpc::imports::agent_model::TEST,
                &json!({"provider": provider, "model": model}),
            );
            match result {
                Ok(value) => {
                    let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
                    let latency_ms = value.get("latency_ms").and_then(Value::as_u64).unwrap_or(0);
                    let message = if ok {
                        format!(
                            "Connected in {}ms{}",
                            latency_ms,
                            value
                                .get("preview")
                                .and_then(Value::as_str)
                                .filter(|text| !text.trim().is_empty())
                                .map(|text| format!(" · reply: {}", truncate_bytes(text, 80)))
                                .unwrap_or_default()
                        )
                    } else {
                        value
                            .get("error")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| "connection test failed".into())
                    };
                    let mut ui = shared.lock_ui();
                    ui.model.test_result = Some(ModelTestResultView {
                        ok,
                        provider: provider.clone(),
                        latency_ms,
                        message: truncate_bytes(&message, 240),
                    });
                    Ok(
                        json!({"ok": ok, "message": truncate_bytes(&message, 240), "latency_ms": latency_ms}),
                    )
                }
                Err(error) => {
                    let message = format!("{}: {}", error.code, error.message);
                    let mut ui = shared.lock_ui();
                    ui.model.test_result = Some(ModelTestResultView {
                        ok: false,
                        provider: provider.clone(),
                        latency_ms: 0,
                        message: truncate_bytes(&message, 240),
                    });
                    Ok(json!({"ok": false, "error": truncate_bytes(&message, 240)}))
                }
            }
        }
        "model.refresh" => {
            refresh_model_state(shared);
            let ui = shared.lock_ui();
            Ok(json!({"refreshed": true, "error": ui.model.error}))
        }
        "model.panel.open" => {
            let mut ui = shared.lock_ui();
            ui.model.menu_open = false;
            ui.model.panel_open = true;
            ui.model.error = None;
            ui.model.notice = None;
            let active = ui.active_session_id.clone();
            let (editing, draft) = initial_editing(&ui, &active);
            ui.model.editing = editing;
            ui.model.draft = draft;
            Ok(json!({"panel_open": true}))
        }
        "model.panel.close" => {
            let mut ui = shared.lock_ui();
            ui.model.panel_open = false;
            ui.model.menu_open = false;
            ui.model.editing = None;
            ui.model.draft = ModelDraft::default();
            ui.model.error = None;
            ui.model.notice = None;
            Ok(json!({"panel_open": false}))
        }
        "model.edit.provider" => {
            let name = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("provider"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut ui = shared.lock_ui();
            if name.is_empty() {
                ui.model.editing = Some(String::new());
                ui.model.draft = ModelDraft::new_provider();
            } else {
                let draft = draft_from_provider(&ui, &name);
                ui.model.editing = Some(name);
                ui.model.draft = draft;
            }
            ui.model.error = None;
            ui.model.notice = None;
            Ok(json!({"editing": ui.model.editing}))
        }
        "model.edit.new" => {
            let mut ui = shared.lock_ui();
            ui.model.editing = Some(String::new());
            ui.model.draft = ModelDraft::new_provider();
            ui.model.error = None;
            ui.model.notice = None;
            Ok(json!({"editing": ""}))
        }
        "model.kind" => {
            let kind = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("openai_chat_completions");
            let mut ui = shared.lock_ui();
            ui.model.draft.kind = kind.to_string();
            Ok(json!({"kind": kind}))
        }
        "model.draft" => handle_model_draft(shared, request),
        "model.draft.effort" => {
            let effort = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("effort"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut ui = shared.lock_ui();
            ui.model.draft.effort = effort.to_string();
            Ok(json!({"effort": effort}))
        }
        "model.save" => handle_model_save(shared, request),
        "model.discover" => handle_model_discover(shared, request),
        "model.pick_model" => {
            let model = request
                .payload
                .as_ref()
                .and_then(|payload| payload.get("model"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut ui = shared.lock_ui();
            if !model.is_empty() {
                ui.model.draft.model = model.clone();
                ui.model.notice = Some(format!("Model set to {model}"));
            }
            Ok(json!({"model": model}))
        }
        "model.select_provider" | "model.select_model" | "model.select_effort" => {
            let mut ui = shared.lock_ui();
            let session_id = ui.active_session_id.clone();
            if session_id.is_empty() {
                return Ok(json!({"ok": false, "error": "no active session"}));
            }
            let mut selection = effective_selection(&ui, &session_id);
            match action {
                "model.select_provider" => {
                    let provider = request
                        .payload
                        .as_ref()
                        .and_then(|payload| payload.get("provider"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if provider.is_empty() {
                        return Ok(json!({"ok": false, "error": "missing provider"}));
                    }
                    selection.provider = Some(provider.to_string());
                    let summary = ui.model.providers.iter().find(|item| item.name == provider);
                    selection.model = summary.and_then(|item| item.model.clone());
                    selection.effort = provider_default_effort(&ui, provider);
                }
                "model.select_model" => {
                    let model = request
                        .payload
                        .as_ref()
                        .and_then(|payload| payload.get("model"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if model.is_empty() {
                        return Ok(json!({"ok": false, "error": "missing model"}));
                    }
                    selection.model = Some(model.to_string());
                    selection.effort = None;
                    ui.model_selections
                        .insert(session_id.clone(), selection.clone());
                    ui.model.menu_open = true;
                    ui.model.menu_effort_model = Some(model.to_string());
                    return Ok(
                        json!({"ok": true, "level": "effort", "selection": effective_selection(&ui, &session_id)}),
                    );
                }
                "model.select_effort" => {
                    let effort = request
                        .payload
                        .as_ref()
                        .and_then(|payload| payload.get("effort"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    selection.effort = if effort.is_empty() {
                        None
                    } else {
                        Some(effort.to_string())
                    };
                }
                _ => {}
            }
            ui.model_selections
                .insert(session_id.clone(), selection.clone());
            ui.model.menu_open = false;
            ui.model.menu_effort_model = None;
            ui.model.menu_info_model = None;
            Ok(json!({"ok": true, "selection": effective_selection(&ui, &session_id)}))
        }
        _ => Ok(json!({"ok": false, "error": "unknown model action"})),
    }
}
