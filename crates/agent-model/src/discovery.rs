use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capabilities::{
    CapabilitySource, ModelCapabilities, ModelCapabilityOverride, ThinkingBudgetRange,
};
use crate::catalog::offline_catalog_entry;
use crate::config::{CompatConfig, ProviderConfig, ProviderKind, SecretString};
use crate::error::{
    collect_sensitive_header_values, http_error, is_sensitive_header_name, redact_secrets_in_text,
    sanitize_error, ProviderError, ProviderErrorCode,
};
use crate::http::HttpTransport;
use crate::registry::ProviderRegistry;
use crate::wire::{merge_header_maps, percent_encode_component};

pub const DEFAULT_DISCOVERY_TIMEOUT_MS: u64 = 10_000;
pub const DEFAULT_DISCOVERY_MAX_PAGES: u32 = 5;
pub const DEFAULT_DISCOVERY_MAX_MODELS: usize = 1_000;

/// Input for `/agent/model` `discover`.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct DiscoverRequest {
    /// Optional configured provider route used for base_url/key/headers/compat defaults.
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<SecretString>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub protocol: Option<ProviderKind>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_pages: Option<u32>,
    #[serde(default)]
    pub max_models: Option<usize>,
    #[serde(default)]
    pub capability_overrides: BTreeMap<String, ModelCapabilityOverride>,
}

impl fmt::Debug for DiscoverRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = self
            .headers
            .iter()
            .map(|(name, value)| {
                let value = if is_sensitive_header_name(name) {
                    "<redacted>".to_string()
                } else {
                    value.clone()
                };
                (name.clone(), value)
            })
            .collect::<BTreeMap<_, _>>();
        f.debug_struct("DiscoverRequest")
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("api_key_env", &self.api_key_env)
            .field("headers", &headers)
            .field("protocol", &self.protocol)
            .field("timeout_ms", &self.timeout_ms)
            .field("max_pages", &self.max_pages)
            .field("max_models", &self.max_models)
            .field("capability_overrides", &self.capability_overrides)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub capabilities: ModelCapabilities,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoverResponse {
    pub protocol: ProviderKind,
    pub base_url: String,
    #[serde(default)]
    pub models: Vec<DiscoveredModel>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

struct RawListModel {
    id: String,
    display_name: Option<String>,
    list_caps: ModelCapabilityOverride,
}

struct ParsedPage {
    models: Vec<RawListModel>,
    next: Option<NextPage>,
    warnings: Vec<String>,
}

enum NextPage {
    SameOriginUrl(String),
    Query(Vec<(String, String)>),
}

struct FetchedModels {
    protocol: ProviderKind,
    models: Vec<RawListModel>,
    warnings: Vec<String>,
}

struct DiscoveryContext<'a> {
    base_url: &'a str,
    route: Option<&'a ProviderConfig>,
    api_key: Option<&'a SecretString>,
    merged_headers: &'a BTreeMap<String, String>,
    timeout_ms: u64,
    max_pages: u32,
    max_models: usize,
    allow_shape_detection: bool,
    secrets: &'a [String],
}

/// Discover models and unified capability metadata without issuing inference calls.
pub fn discover_models(
    registry: &ProviderRegistry,
    request: DiscoverRequest,
) -> Result<DiscoverResponse, ProviderError> {
    let route = match request
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) => Some(registry.route_config(name)?),
        None => None,
    };
    let base_url = resolve_base_url(&request, route)?;
    if request.protocol == Some(ProviderKind::Mock) {
        return Err(ProviderError::invalid_request(
            "mock protocol does not support model discovery",
        ));
    }
    let explicit_protocol = request.protocol.or_else(|| {
        route
            .map(|config| config.kind)
            .filter(|kind| *kind != ProviderKind::Mock)
    });
    let api_key = resolve_key(&request, route)?;
    let mut merged_headers = BTreeMap::new();
    if let Some(route) = route {
        merged_headers = merge_header_maps(&merged_headers, &route.headers);
    }
    merged_headers = merge_header_maps(&merged_headers, &request.headers);

    let mut secrets = Vec::new();
    if let Some(key) = &api_key {
        if !key.is_empty() {
            secrets.push(key.expose().to_string());
        }
    }
    if let Some(route) = route {
        if let Some(key) = &route.api_key {
            if !key.is_empty() {
                secrets.push(key.expose().to_string());
            }
        }
    }
    secrets.extend(collect_sensitive_header_values(&merged_headers));
    secrets.sort();
    secrets.dedup();

    let timeout_ms = match request.timeout_ms {
        Some(0) => {
            return Err(ProviderError::invalid_config(
                "discovery timeout_ms must be greater than zero",
            ))
        }
        Some(timeout_ms) => timeout_ms,
        None => DEFAULT_DISCOVERY_TIMEOUT_MS,
    };
    let max_pages = request
        .max_pages
        .unwrap_or(DEFAULT_DISCOVERY_MAX_PAGES)
        .clamp(1, 20);
    let max_models = request
        .max_models
        .unwrap_or(DEFAULT_DISCOVERY_MAX_MODELS)
        .clamp(1, 5_000);
    let allow_shape_detection = explicit_protocol.is_none();
    let candidates = if let Some(protocol) = explicit_protocol {
        vec![protocol]
    } else if base_url.to_ascii_lowercase().contains("/responses") {
        vec![
            ProviderKind::OpenAiResponses,
            ProviderKind::AnthropicMessages,
            ProviderKind::GoogleGemini,
        ]
    } else {
        vec![
            ProviderKind::OpenAiChatCompletions,
            ProviderKind::AnthropicMessages,
            ProviderKind::GoogleGemini,
        ]
    };

    let context = DiscoveryContext {
        base_url: &base_url,
        route,
        api_key: api_key.as_ref(),
        merged_headers: &merged_headers,
        timeout_ms,
        max_pages,
        max_models,
        allow_shape_detection,
        secrets: &secrets,
    };
    let mut attempts = Vec::new();
    for protocol in candidates {
        match fetch_protocol_models(protocol, &context) {
            Ok(fetched) => {
                let mut warnings = fetched.warnings;
                if explicit_protocol.is_none() {
                    for attempt in &attempts {
                        warnings.push(format!("probe skipped: {attempt}"));
                    }
                    if fetched.protocol == ProviderKind::OpenAiChatCompletions
                        && !base_url.to_ascii_lowercase().contains("/responses")
                    {
                        warnings.push(
                            "protocol not specified: selected openai_chat_completions from the shared OpenAI-compatible /models endpoint; pass protocol=openai_responses to force the Responses API"
                                .into(),
                        );
                    }
                }
                let models = fetched
                    .models
                    .into_iter()
                    .map(|raw| build_model(raw, route, &request))
                    .collect();
                let warnings = warnings
                    .into_iter()
                    .map(|warning| redact_secrets_in_text(&warning, &secrets))
                    .collect();
                return Ok(DiscoverResponse {
                    protocol: fetched.protocol,
                    base_url,
                    models,
                    warnings,
                });
            }
            Err(error) => {
                let error = sanitize_error(error, &secrets);
                if explicit_protocol.is_some() {
                    let mut wrapped = error;
                    wrapped.message = format!(
                        "model discovery failed for {}: {}",
                        protocol.as_str(),
                        wrapped.message
                    );
                    return Err(wrapped);
                }
                attempts.push(format!("{}: {}", protocol.as_str(), error));
            }
        }
    }
    Err(ProviderError::new(
        ProviderErrorCode::DiscoveryFailed,
        format!(
            "model discovery failed for all attempted protocols: {}",
            attempts.join("; ")
        ),
    ))
}

fn resolve_base_url(
    request: &DiscoverRequest,
    route: Option<&ProviderConfig>,
) -> Result<String, ProviderError> {
    let configured = request
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            route.and_then(|config| {
                config
                    .base_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            })
        })
        .or_else(|| route.and_then(|config| config.kind.default_base_url().map(str::to_string)));
    let base = configured.ok_or_else(|| {
        ProviderError::invalid_config(
            "discover requires base_url or a configured provider route with base_url",
        )
    })?;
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
    Ok(base.trim_end_matches('/').to_string())
}

fn resolve_key(
    request: &DiscoverRequest,
    route: Option<&ProviderConfig>,
) -> Result<Option<SecretString>, ProviderError> {
    if let Some(key) = &request.api_key {
        if !key.expose().trim().is_empty() {
            return Ok(Some(SecretString::new(key.expose().trim())));
        }
    }
    if let Some(env_name) = request
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        return match std::env::var(env_name) {
            Ok(value) if !value.trim().is_empty() => Ok(Some(SecretString::new(value.trim()))),
            _ => Err(ProviderError::missing_credential(
                "model_discovery",
                Some(env_name),
            )),
        };
    }
    if let Some(route) = route {
        return route.resolve_api_key();
    }
    Ok(None)
}

fn fetch_protocol_models(
    protocol: ProviderKind,
    context: &DiscoveryContext<'_>,
) -> Result<FetchedModels, ProviderError> {
    let mut active_protocol = protocol;
    let mut models = Vec::new();
    let mut warnings = Vec::new();
    let mut next_url: Option<String> = None;
    let mut seen_urls = BTreeSet::new();
    let mut page = 0u32;
    while page < context.max_pages {
        if models.len() >= context.max_models {
            warnings.push(format!(
                "model discovery stopped after reaching max_models={}",
                context.max_models
            ));
            break;
        }
        let endpoint = models_endpoint(
            active_protocol,
            context.base_url,
            context.route.map(|config| &config.compat),
        )?;
        let url = next_url.clone().unwrap_or_else(|| endpoint.clone());
        if !seen_urls.insert(url.clone()) {
            warnings.push("model discovery stopped on repeated pagination URL".into());
            break;
        }
        let headers = discovery_headers(
            active_protocol,
            context.route,
            context.api_key,
            context.merged_headers,
        );
        let transport_config = ProviderConfig {
            kind: active_protocol,
            base_url: Some(context.base_url.to_string()),
            timeout_ms: context.timeout_ms,
            connect_timeout_ms: context.timeout_ms.min(5_000),
            stream_idle_timeout_ms: context.timeout_ms,
            ..ProviderConfig::default()
        };
        let raw = match HttpTransport::send_get(&transport_config, &url, &headers) {
            Ok(raw) => raw,
            Err(error) => {
                let error = sanitize_error(
                    error.with_provider(active_protocol.as_str()),
                    context.secrets,
                );
                if page == 0 {
                    return Err(error);
                }
                warnings.push(format!(
                    "pagination stopped after page {} failed: {error}",
                    page + 1
                ));
                break;
            }
        };
        if !(200..300).contains(&raw.status) {
            let error = sanitize_error(
                http_error(
                    active_protocol.as_str(),
                    raw.status,
                    &raw.headers,
                    &raw.body,
                ),
                context.secrets,
            );
            if page == 0 {
                return Err(error);
            }
            warnings.push(format!(
                "pagination stopped after page {} failed: {error}",
                page + 1
            ));
            break;
        }
        let value: Value = match serde_json::from_slice(&raw.body) {
            Ok(value) => value,
            Err(error) => {
                let error = sanitize_error(
                    ProviderError::malformed_response(
                        active_protocol.as_str(),
                        format!("model list response is not valid JSON: {error}"),
                    )
                    .with_status(raw.status),
                    context.secrets,
                );
                if page == 0 {
                    return Err(error);
                }
                warnings.push(format!(
                    "pagination stopped after page {} failed: {error}",
                    page + 1
                ));
                break;
            }
        };
        if page == 0
            && context.allow_shape_detection
            && matches!(
                active_protocol,
                ProviderKind::OpenAiChatCompletions | ProviderKind::OpenAiResponses
            )
            && looks_like_anthropic_models(&value)
        {
            active_protocol = ProviderKind::AnthropicMessages;
            warnings.push(
                "detected Anthropic model-list response shape at the shared /v1/models endpoint"
                    .into(),
            );
        }
        let parsed = parse_models_page(active_protocol, &value)?;
        warnings.extend(parsed.warnings);
        for raw_model in parsed.models {
            if models.len() >= context.max_models {
                break;
            }
            models.push(raw_model);
        }
        page += 1;
        if models.len() >= context.max_models {
            if parsed.next.is_some() {
                warnings.push(format!(
                    "model discovery stopped after reaching max_models={}",
                    context.max_models
                ));
            }
            break;
        }
        let Some(next) = parsed.next else {
            next_url = None;
            break;
        };
        let endpoint = models_endpoint(
            active_protocol,
            context.base_url,
            context.route.map(|config| &config.compat),
        )?;
        let Some(built) = build_next_url(&endpoint, context.base_url, &next, &mut warnings) else {
            next_url = None;
            break;
        };
        if seen_urls.contains(&built) {
            warnings.push("model discovery stopped on repeated pagination URL".into());
            next_url = None;
            break;
        }
        next_url = Some(built);
    }
    if page >= context.max_pages && next_url.is_some() {
        warnings.push(format!(
            "pagination truncated after max_pages={}",
            context.max_pages
        ));
    }
    Ok(FetchedModels {
        protocol: active_protocol,
        models,
        warnings,
    })
}

fn models_endpoint(
    protocol: ProviderKind,
    base_url: &str,
    compat: Option<&CompatConfig>,
) -> Result<String, ProviderError> {
    let base = base_url.trim_end_matches('/');
    match protocol {
        ProviderKind::OpenAiChatCompletions | ProviderKind::OpenAiResponses => {
            let base = base
                .strip_suffix("/responses")
                .or_else(|| base.strip_suffix("/chat/completions"))
                .unwrap_or(base);
            if base.ends_with("/models") {
                Ok(base.to_string())
            } else {
                Ok(format!("{base}/models"))
            }
        }
        ProviderKind::AnthropicMessages => {
            let base = base.strip_suffix("/messages").unwrap_or(base);
            if base.ends_with("/models") {
                Ok(base.to_string())
            } else if base.ends_with("/v1") {
                Ok(format!("{base}/models"))
            } else {
                Ok(format!("{base}/v1/models"))
            }
        }
        ProviderKind::GoogleGemini => {
            let version = compat
                .and_then(|config| config.gemini_api_version.as_deref())
                .unwrap_or("v1beta")
                .trim_matches('/');
            if base.ends_with("/models") {
                Ok(base.to_string())
            } else if base.ends_with("/v1beta")
                || base.ends_with("/v1")
                || base.ends_with("/v1alpha")
            {
                Ok(format!("{base}/models"))
            } else {
                Ok(format!("{base}/{version}/models"))
            }
        }
        ProviderKind::Mock => Err(ProviderError::invalid_request(
            "mock protocol does not support model discovery",
        )),
    }
}

fn discovery_headers(
    protocol: ProviderKind,
    route: Option<&ProviderConfig>,
    api_key: Option<&SecretString>,
    merged_headers: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let compat = route.map(|config| &config.compat);
    let mut headers = BTreeMap::new();
    insert_header_ci(&mut headers, "accept", "application/json");
    insert_header_ci(
        &mut headers,
        "user-agent",
        &format!("clevis-banana-agent-model/{}", env!("CARGO_PKG_VERSION")),
    );
    match protocol {
        ProviderKind::OpenAiChatCompletions | ProviderKind::OpenAiResponses => {
            if let Some(key) = api_key {
                if !key.is_empty() {
                    insert_header_ci(
                        &mut headers,
                        "authorization",
                        &format!("Bearer {}", key.expose()),
                    );
                }
            }
        }
        ProviderKind::AnthropicMessages => {
            let version = compat
                .and_then(|config| config.anthropic_version.as_deref())
                .unwrap_or("2023-06-01");
            insert_header_ci(&mut headers, "anthropic-version", version);
            if let Some(beta) = compat
                .map(|config| config.anthropic_beta.as_slice())
                .filter(|beta| !beta.is_empty())
            {
                insert_header_ci(&mut headers, "anthropic-beta", &beta.join(","));
            }
            if let Some(key) = api_key {
                if !key.is_empty() {
                    insert_header_ci(&mut headers, "x-api-key", key.expose());
                }
            }
        }
        ProviderKind::GoogleGemini => {
            if let Some(key) = api_key {
                if !key.is_empty() {
                    insert_header_ci(&mut headers, "x-goog-api-key", key.expose());
                }
            }
        }
        ProviderKind::Mock => {}
    }
    for (name, value) in merged_headers {
        insert_header_ci(&mut headers, name, value);
    }
    headers
}

fn insert_header_ci(map: &mut BTreeMap<String, String>, name: &str, value: &str) {
    if let Some(existing) = map
        .keys()
        .find(|key| key.eq_ignore_ascii_case(name))
        .cloned()
    {
        map.remove(&existing);
    }
    map.insert(name.to_string(), value.to_string());
}

fn looks_like_anthropic_models(value: &Value) -> bool {
    if value.get("object").and_then(Value::as_str) == Some("list") {
        return false;
    }
    if let Some(items) = value.get("data").and_then(Value::as_array) {
        if let Some(first) = items.first() {
            if first.get("type").and_then(Value::as_str) == Some("model")
                && first.get("owned_by").is_none()
            {
                return true;
            }
            if first.get("owned_by").is_some()
                || first.get("object").and_then(Value::as_str) == Some("model")
            {
                return false;
            }
        }
    }
    value.get("has_more").is_some()
        || value.get("first_id").is_some()
        || value.get("last_id").is_some()
}

fn parse_models_page(protocol: ProviderKind, value: &Value) -> Result<ParsedPage, ProviderError> {
    match protocol {
        ProviderKind::OpenAiChatCompletions | ProviderKind::OpenAiResponses => {
            parse_openai_page(protocol, value)
        }
        ProviderKind::AnthropicMessages => parse_anthropic_page(value),
        ProviderKind::GoogleGemini => parse_gemini_page(value),
        ProviderKind::Mock => Err(ProviderError::invalid_request(
            "mock protocol does not support model discovery",
        )),
    }
}

fn parse_openai_page(protocol: ProviderKind, value: &Value) -> Result<ParsedPage, ProviderError> {
    let items = if let Some(array) = value.as_array() {
        array.as_slice()
    } else if let Some(array) = value.get("data").and_then(Value::as_array) {
        array.as_slice()
    } else if let Some(array) = value.get("models").and_then(Value::as_array) {
        array.as_slice()
    } else {
        return Err(ProviderError::new(
            ProviderErrorCode::DiscoveryFailed,
            "model list response has no data/models array",
        )
        .with_provider(protocol.as_str()));
    };
    let mut models = Vec::new();
    let mut skipped = 0usize;
    for item in items {
        if let Some(model) = parse_raw_model(item, protocol) {
            models.push(model);
        } else {
            skipped += 1;
        }
    }
    let mut warnings = Vec::new();
    if skipped > 0 {
        warnings.push(format!(
            "skipped {skipped} model list entries without an id"
        ));
    }
    let next = common_next(value, protocol, &mut warnings);
    Ok(ParsedPage {
        models,
        next,
        warnings,
    })
}

fn parse_anthropic_page(value: &Value) -> Result<ParsedPage, ProviderError> {
    let items = if let Some(array) = value.get("data").and_then(Value::as_array) {
        array.as_slice()
    } else if let Some(array) = value.get("models").and_then(Value::as_array) {
        array.as_slice()
    } else if let Some(array) = value.as_array() {
        array.as_slice()
    } else {
        return Err(ProviderError::new(
            ProviderErrorCode::DiscoveryFailed,
            "Anthropic model list response has no data array",
        )
        .with_provider(ProviderKind::AnthropicMessages.as_str()));
    };
    let mut models = Vec::new();
    let mut skipped = 0usize;
    for item in items {
        if let Some(model) = parse_raw_model(item, ProviderKind::AnthropicMessages) {
            models.push(model);
        } else {
            skipped += 1;
        }
    }
    let mut warnings = Vec::new();
    if skipped > 0 {
        warnings.push(format!(
            "skipped {skipped} model list entries without an id"
        ));
    }
    let next = common_next(value, ProviderKind::AnthropicMessages, &mut warnings);
    Ok(ParsedPage {
        models,
        next,
        warnings,
    })
}

fn parse_gemini_page(value: &Value) -> Result<ParsedPage, ProviderError> {
    let items = if let Some(array) = value.get("models").and_then(Value::as_array) {
        array.as_slice()
    } else if let Some(array) = value.get("data").and_then(Value::as_array) {
        array.as_slice()
    } else {
        return Err(ProviderError::new(
            ProviderErrorCode::DiscoveryFailed,
            "Gemini model list response has no models array",
        )
        .with_provider(ProviderKind::GoogleGemini.as_str()));
    };
    let mut models = Vec::new();
    let mut skipped = 0usize;
    for item in items {
        if item.is_object() && !gemini_model_is_chat(item) {
            continue;
        }
        if let Some(model) = parse_raw_model(item, ProviderKind::GoogleGemini) {
            models.push(model);
        } else {
            skipped += 1;
        }
    }
    let mut warnings = Vec::new();
    if skipped > 0 {
        warnings.push(format!(
            "skipped {skipped} model list entries without an id"
        ));
    }
    let next = value
        .get("nextPageToken")
        .and_then(Value::as_str)
        .or_else(|| value.get("next_page_token").and_then(Value::as_str))
        .filter(|token| !token.is_empty())
        .map(|token| NextPage::Query(vec![("pageToken".into(), token.to_string())]))
        .or_else(|| common_next(value, ProviderKind::GoogleGemini, &mut warnings));
    Ok(ParsedPage {
        models,
        next,
        warnings,
    })
}

fn gemini_model_is_chat(item: &Value) -> bool {
    match item
        .get("supportedGenerationMethods")
        .and_then(Value::as_array)
    {
        Some(methods) if !methods.is_empty() => methods
            .iter()
            .filter_map(Value::as_str)
            .any(|method| method == "generateContent" || method == "streamGenerateContent"),
        _ => true,
    }
}

fn common_next(
    value: &Value,
    protocol: ProviderKind,
    warnings: &mut Vec<String>,
) -> Option<NextPage> {
    for key in ["next_page_token", "nextPageToken"] {
        if let Some(token) = value
            .get(key)
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
        {
            return Some(NextPage::Query(vec![(
                "page_token".into(),
                token.to_string(),
            )]));
        }
    }
    for key in ["next_cursor", "nextCursor"] {
        if let Some(token) = value
            .get(key)
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
        {
            return Some(NextPage::Query(vec![("cursor".into(), token.to_string())]));
        }
    }
    for path in ["/links/next", "/next_page", "/nextPage", "/next"] {
        if let Some(next) = value
            .pointer(path)
            .and_then(Value::as_str)
            .filter(|next| !next.is_empty())
        {
            if next.starts_with("http://") || next.starts_with("https://") || next.starts_with('/')
            {
                return Some(NextPage::SameOriginUrl(next.to_string()));
            }
            return Some(NextPage::Query(vec![(
                "page_token".into(),
                next.to_string(),
            )]));
        }
    }
    if value.get("has_more").and_then(Value::as_bool) == Some(true) {
        if let Some(last_id) = value
            .get("last_id")
            .and_then(Value::as_str)
            .or_else(|| value.get("lastId").and_then(Value::as_str))
            .filter(|last_id| !last_id.is_empty())
        {
            let key = if protocol == ProviderKind::AnthropicMessages {
                "after_id"
            } else {
                "after"
            };
            return Some(NextPage::Query(vec![(key.into(), last_id.to_string())]));
        }
        warnings.push("model list reports has_more=true but no pagination cursor".into());
    }
    None
}

fn build_next_url(
    endpoint: &str,
    base_url: &str,
    next: &NextPage,
    warnings: &mut Vec<String>,
) -> Option<String> {
    match next {
        NextPage::Query(params) => {
            let mut url = endpoint.to_string();
            for (key, value) in params {
                let separator = if url.contains('?') { '&' } else { '?' };
                url.push(separator);
                url.push_str(key);
                url.push('=');
                url.push_str(&percent_encode_component(value));
            }
            Some(url)
        }
        NextPage::SameOriginUrl(next_url) => {
            let origin = url_origin(endpoint)
                .or_else(|| url_origin(base_url))
                .unwrap_or_default();
            if next_url.starts_with("http://") || next_url.starts_with("https://") {
                if !origin.is_empty() && next_url.starts_with(&origin) {
                    Some(next_url.clone())
                } else {
                    warnings
                        .push("pagination stopped: next URL points to a different origin".into());
                    None
                }
            } else if next_url.starts_with('/') {
                Some(format!("{origin}{next_url}"))
            } else {
                Some(format!("{endpoint}/{}", next_url.trim_start_matches('/')))
            }
        }
    }
}

fn url_origin(url: &str) -> Option<String> {
    let scheme_end = url.find("://")? + 3;
    let rest = &url[scheme_end..];
    let end = rest
        .find('/')
        .map(|index| scheme_end + index)
        .unwrap_or(url.len());
    Some(url[..end].to_string())
}

fn parse_raw_model(item: &Value, protocol: ProviderKind) -> Option<RawListModel> {
    match item {
        Value::String(id) => {
            let id = id.trim();
            if id.is_empty() {
                return None;
            }
            Some(RawListModel {
                id: id.to_string(),
                display_name: None,
                list_caps: ModelCapabilityOverride::default(),
            })
        }
        Value::Object(_) => {
            let raw_id = if protocol == ProviderKind::GoogleGemini {
                item.get("name")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("id").and_then(Value::as_str))
            } else {
                item.get("id")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("name").and_then(Value::as_str))
            }?;
            let id = if protocol == ProviderKind::GoogleGemini {
                raw_id.strip_prefix("models/").unwrap_or(raw_id)
            } else {
                raw_id
            }
            .trim()
            .to_string();
            if id.is_empty() {
                return None;
            }
            let display_name = item
                .get("display_name")
                .and_then(Value::as_str)
                .or_else(|| item.get("displayName").and_then(Value::as_str))
                .or_else(|| {
                    item.get("name")
                        .and_then(Value::as_str)
                        .filter(|name| *name != id)
                })
                .map(str::to_string);
            Some(RawListModel {
                id,
                display_name,
                list_caps: parse_list_capabilities(item),
            })
        }
        _ => None,
    }
}

fn build_model(
    raw: RawListModel,
    route: Option<&ProviderConfig>,
    request: &DiscoverRequest,
) -> DiscoveredModel {
    let mut capabilities = ModelCapabilities::default();
    if let Some(catalog) = offline_catalog_entry(&raw.id) {
        capabilities.apply_override(&catalog, CapabilitySource::Catalog);
    }
    capabilities.apply_override(&raw.list_caps, CapabilitySource::List);
    if let Some(route) = route {
        if let Some(entry) = find_override(&route.model_capabilities, &raw.id) {
            capabilities.apply_override(entry, CapabilitySource::Override);
        }
    }
    if let Some(entry) = find_override(&request.capability_overrides, &raw.id) {
        capabilities.apply_override(entry, CapabilitySource::Override);
    }
    DiscoveredModel {
        id: raw.id,
        display_name: raw.display_name,
        capabilities,
    }
}

fn find_override<'a>(
    map: &'a BTreeMap<String, ModelCapabilityOverride>,
    id: &str,
) -> Option<&'a ModelCapabilityOverride> {
    if let Some(entry) = map.get(id) {
        return Some(entry);
    }
    let lower = id.to_ascii_lowercase();
    map.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(&lower))
        .map(|(_, value)| value)
}

fn get_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for segment in path.split('.') {
        current = current.get(segment)?;
    }
    Some(current)
}

fn first_value<'a>(value: &'a Value, paths: &[&str]) -> Option<&'a Value> {
    paths.iter().find_map(|path| get_path(value, path))
}

fn value_as_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| {
            value
                .as_i64()
                .filter(|value| *value >= 0)
                .map(|value| value as u64)
        })
        .or_else(|| {
            value
                .as_str()
                .and_then(|text| text.trim().parse::<u64>().ok())
        })
}

fn first_u64(value: &Value, paths: &[&str]) -> Option<u64> {
    first_value(value, paths).and_then(value_as_u64)
}

fn value_as_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::Object(object) => object
            .get("supported")
            .and_then(Value::as_bool)
            .or_else(|| object.get("enabled").and_then(Value::as_bool)),
        _ => None,
    }
}

fn first_bool(value: &Value, paths: &[&str]) -> Option<bool> {
    first_value(value, paths).and_then(value_as_bool)
}

fn parse_string_array(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::Array(items) => {
            let values = items
                .iter()
                .filter_map(|item| match item {
                    Value::String(text) => Some(text.as_str()),
                    Value::Object(object) => object
                        .get("effort")
                        .or_else(|| object.get("level"))
                        .or_else(|| object.get("id"))
                        .or_else(|| object.get("name"))
                        .and_then(Value::as_str),
                    _ => None,
                })
                .map(|item| item.trim().to_ascii_lowercase())
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>();
            if values.is_empty() {
                None
            } else {
                Some(dedup_preserve(values))
            }
        }
        Value::Object(object) => {
            let values = object
                .iter()
                .filter(|(_, value)| !value.is_null() && value.as_bool() != Some(false))
                .map(|(key, _)| key.trim().to_ascii_lowercase())
                .filter(|key| !key.is_empty())
                .collect::<Vec<_>>();
            if values.is_empty() {
                None
            } else {
                Some(dedup_preserve(values))
            }
        }
        Value::String(text) => {
            let value = text.trim().to_ascii_lowercase();
            if value.is_empty() {
                None
            } else {
                Some(vec![value])
            }
        }
        _ => None,
    }
}

fn dedup_preserve(values: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    values
        .into_iter()
        .filter(|value| seen.insert(value.clone()))
        .collect()
}

fn first_string_array(value: &Value, paths: &[&str]) -> Option<Vec<String>> {
    first_value(value, paths).and_then(parse_string_array)
}

fn array_contains_any(value: &Value, paths: &[&str], needles: &[&str]) -> bool {
    first_value(value, paths)
        .and_then(Value::as_array)
        .map(|items| {
            items.iter().filter_map(Value::as_str).any(|item| {
                let lower = item.to_ascii_lowercase();
                needles
                    .iter()
                    .any(|needle| lower == *needle || lower.contains(needle))
            })
        })
        .unwrap_or(false)
}

fn parse_modalities(value: &Value) -> Option<Vec<String>> {
    let values = match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.trim().to_ascii_lowercase()),
                Value::Object(object) => object
                    .get("input")
                    .or_else(|| object.get("inputs"))
                    .or_else(|| object.get("modalities"))
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|item| item.trim().to_ascii_lowercase())
                            .collect::<Vec<_>>()
                            .join(" ")
                    }),
                _ => None,
            })
            .flat_map(|item| {
                item.split(['+', ',', '/', ' '])
                    .map(|part| part.trim().to_string())
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>(),
        Value::String(text) => text
            .split(['+', ',', '/', ' '])
            .map(|item| item.trim().to_ascii_lowercase())
            .filter(|item| !item.is_empty())
            .collect::<Vec<_>>(),
        Value::Object(object) => object
            .get("input")
            .or_else(|| object.get("inputs"))
            .or_else(|| object.get("modalities"))
            .and_then(parse_modalities)
            .unwrap_or_default(),
        _ => return None,
    };
    let values = dedup_preserve(values.into_iter().filter(|item| !item.is_empty()).collect());
    if values.is_empty() {
        None
    } else {
        Some(values)
    }
}

fn parse_budget(value: &Value) -> Option<ThinkingBudgetRange> {
    let object = value.as_object()?;
    let min = object
        .get("min_tokens")
        .or_else(|| object.get("minTokens"))
        .or_else(|| object.get("min"))
        .and_then(value_as_u64)?;
    let max = object
        .get("max_tokens")
        .or_else(|| object.get("maxTokens"))
        .or_else(|| object.get("max"))
        .and_then(value_as_u64)?;
    if min > max || max > u32::MAX as u64 {
        return None;
    }
    Some(ThinkingBudgetRange {
        min_tokens: min as u32,
        max_tokens: max as u32,
    })
}

fn parse_list_capabilities(item: &Value) -> ModelCapabilityOverride {
    let context_window = first_u64(
        item,
        &[
            "context_window",
            "contextWindow",
            "context_length",
            "contextLength",
            "context_size",
            "max_context_tokens",
            "max_input_tokens",
            "input_token_limit",
            "inputTokenLimit",
            "limits.context",
            "limit.context",
            "capabilities.context_window",
            "capabilities.contextWindow",
        ],
    );
    let max_output_tokens = first_u64(
        item,
        &[
            "max_output_tokens",
            "maxOutputTokens",
            "output_token_limit",
            "outputTokenLimit",
            "max_completion_tokens",
            "maxTokens",
            "max_tokens",
            "limits.output",
            "limit.output",
            "top_provider.max_completion_tokens",
            "top_provider.max_output_tokens",
            "capabilities.max_output_tokens",
        ],
    );
    let mut tool_calling = first_bool(
        item,
        &[
            "capabilities.tool_calling",
            "capabilities.tool_calling.supported",
            "capabilities.tools",
            "capabilities.tools.supported",
            "capabilities.function_calling",
            "capabilities.function_calling.supported",
            "capabilities.tool_use",
            "capabilities.tool_use.supported",
            "tool_calling",
            "supports_tools",
            "supports_function_calling",
            "function_calling",
            "tools",
        ],
    );
    if tool_calling.is_none()
        && (array_contains_any(
            item,
            &["supported_parameters"],
            &["tools", "tool_choice", "function_calling", "tool_use"],
        ) || array_contains_any(
            item,
            &["capabilities", "capabilities.features", "features"],
            &["tools", "tool_calling", "function_calling"],
        ))
    {
        tool_calling = Some(true);
    }
    let mut structured_output = first_bool(
        item,
        &[
            "capabilities.structured_output",
            "capabilities.structured_output.supported",
            "capabilities.structured_outputs",
            "capabilities.structured_outputs.supported",
            "capabilities.json_mode",
            "capabilities.response_format",
            "structured_output",
            "structured_outputs",
            "supports_structured_output",
            "supports_json_schema",
            "json_mode",
            "response_format",
        ],
    );
    if structured_output.is_none()
        && (array_contains_any(
            item,
            &["supported_parameters"],
            &[
                "response_format",
                "structured_outputs",
                "json_schema",
                "json_mode",
            ],
        ) || array_contains_any(
            item,
            &["capabilities", "capabilities.features", "features"],
            &[
                "structured_output",
                "structured_outputs",
                "json_schema",
                "response_format",
            ],
        ))
    {
        structured_output = Some(true);
    }
    let input_modalities = first_value(
        item,
        &[
            "input_modalities",
            "inputModalities",
            "capabilities.input_modalities",
            "architecture.input_modalities",
            "modalities.input",
            "modalities",
            "architecture.modalities.input",
            "architecture.modalities",
            "modality",
        ],
    )
    .and_then(parse_modalities);
    let mut vision = first_bool(
        item,
        &[
            "capabilities.vision",
            "capabilities.vision.supported",
            "capabilities.image_input",
            "capabilities.image_input.supported",
            "capabilities.images",
            "capabilities.images.supported",
            "capabilities.multimodal",
            "vision",
            "supports_vision",
            "supports_image_input",
            "image_input",
        ],
    );
    if vision.is_none() {
        if let Some(modalities) = &input_modalities {
            // An explicit input-modality list that lacks image/vision is real
            // catalog metadata for a text-only model; record it as false so
            // the composer warns before sending an image.
            vision = Some(
                modalities
                    .iter()
                    .any(|item| item == "image" || item == "images" || item == "vision"),
            );
        }
    }
    if vision.is_none()
        && array_contains_any(
            item,
            &["capabilities", "capabilities.features", "features"],
            &["vision", "image_input", "images", "multimodal"],
        )
    {
        vision = Some(true);
    }
    let mut reasoning_supported = first_bool(
        item,
        &[
            "capabilities.reasoning",
            "capabilities.reasoning.supported",
            "capabilities.thinking",
            "capabilities.thinking.supported",
            "reasoning",
            "supports_reasoning",
            "thinking",
            "thinking.supported",
            "supports_thinking",
        ],
    );
    let reasoning_efforts = first_string_array(
        item,
        &[
            "capabilities.reasoning_efforts",
            "capabilities.reasoning.efforts",
            "capabilities.reasoning.levels",
            "capabilities.thinking.efforts",
            "capabilities.thinking.levels",
            "reasoning_efforts",
            "reasoningEfforts",
            "reasoning_levels",
            "reasoningLevels",
            "supported_reasoning_efforts",
            "supported_reasoning_levels",
            "supportedReasoningLevels",
            "capabilities.reasoning_levels",
            "capabilities.reasoning.levels",
            "thinking_levels",
            "thinkingLevels",
            "thinking_level_map",
            "thinkingLevelMap",
        ],
    );
    if reasoning_supported.is_none()
        && reasoning_efforts
            .as_ref()
            .map(|efforts| !efforts.is_empty())
            .unwrap_or(false)
    {
        reasoning_supported = Some(true);
    }
    let thinking_budget = first_value(
        item,
        &[
            "thinking_budget",
            "thinkingBudget",
            "reasoning_budget",
            "thinking_budget_tokens",
            "capabilities.thinking_budget",
            "capabilities.thinking.budget",
            "capabilities.thinking.budget_tokens",
            "capabilities.reasoning.budget",
        ],
    )
    .and_then(parse_budget);
    ModelCapabilityOverride {
        context_window,
        max_output_tokens,
        tool_calling,
        structured_output,
        vision,
        input_modalities,
        reasoning_supported,
        reasoning_efforts,
        thinking_budget,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_merge_prefers_list_then_override_and_keeps_unknown() {
        let item = serde_json::json!({
            "id": "gpt-5",
            "context_length": 123456,
            "capabilities": {"tool_calling": true, "vision": false},
            "supported_parameters": ["tools", "response_format"],
            "reasoning_efforts": ["low", "high"]
        });
        let list_caps = parse_list_capabilities(&item);
        let mut caps = ModelCapabilities::default();
        caps.apply_override(
            &offline_catalog_entry("gpt-5").unwrap(),
            CapabilitySource::Catalog,
        );
        caps.apply_override(&list_caps, CapabilitySource::List);
        assert_eq!(caps.context_window.value, Some(123456));
        assert_eq!(caps.context_window.source, CapabilitySource::List);
        assert_eq!(caps.max_output_tokens.value, Some(128_000));
        assert_eq!(caps.max_output_tokens.source, CapabilitySource::Catalog);
        assert_eq!(caps.vision.value, Some(false));
        assert_eq!(
            caps.reasoning.efforts.value,
            Some(vec!["low".into(), "high".into()])
        );
        let override_entry = ModelCapabilityOverride {
            context_window: Some(999),
            thinking_budget: Some(ThinkingBudgetRange {
                min_tokens: 1024,
                max_tokens: 8192,
            }),
            ..ModelCapabilityOverride::default()
        };
        caps.apply_override(&override_entry, CapabilitySource::Override);
        assert_eq!(caps.context_window.value, Some(999));
        assert_eq!(caps.context_window.source, CapabilitySource::Override);
        assert_eq!(
            caps.reasoning.thinking_budget.value,
            Some(ThinkingBudgetRange {
                min_tokens: 1024,
                max_tokens: 8192
            })
        );
        assert_eq!(
            caps.reasoning.thinking_budget.source,
            CapabilitySource::Override
        );
    }

    #[test]
    fn parses_reasoning_levels_and_object_modalities_from_catalog() {
        let item = serde_json::json!({
            "id": "opencode-go/deepseek-v4.1-flash-free",
            "context_length": 200000,
            "max_output_tokens": 32000,
            "reasoning": true,
            "reasoning_levels": ["low", "high", "max"],
            "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}, {"effort": "max"}],
            "modalities": {"input": ["text", "image"], "output": ["text"]},
            "supported_parameters": ["tools", "tool_choice", "reasoning"]
        });
        let caps = parse_list_capabilities(&item);
        assert_eq!(
            caps.reasoning_efforts,
            Some(vec!["low".into(), "high".into(), "max".into()])
        );
        assert_eq!(caps.reasoning_supported, Some(true));
        assert_eq!(
            caps.input_modalities,
            Some(vec!["text".into(), "image".into()])
        );
        assert_eq!(caps.vision, Some(true));
        assert_eq!(caps.context_window, Some(200000));
        assert_eq!(caps.max_output_tokens, Some(32000));

        let objects_only = serde_json::json!({
            "id": "custom",
            "supported_reasoning_levels": [{"effort": "high"}, {"level": "low"}]
        });
        let caps = parse_list_capabilities(&objects_only);
        assert_eq!(
            caps.reasoning_efforts,
            Some(vec!["high".into(), "low".into()])
        );
        assert_eq!(caps.reasoning_supported, Some(true));

        let text_only = serde_json::json!({
            "id": "text-only",
            "modalities": {"input": ["text"], "output": ["text"]}
        });
        let caps = parse_list_capabilities(&text_only);
        assert_eq!(caps.input_modalities, Some(vec!["text".into()]));
        assert_eq!(caps.vision, Some(false));
    }

    #[test]
    fn unknown_model_without_list_fields_stays_unknown() {
        let item = serde_json::json!({"id": "custom-unknown-model"});
        let caps = parse_list_capabilities(&item);
        assert!(caps.is_empty());
        let mut merged = ModelCapabilities::default();
        merged.apply_override(&caps, CapabilitySource::List);
        assert_eq!(merged.context_window.value, None);
        assert_eq!(merged.context_window.source, CapabilitySource::Unknown);
        assert_eq!(merged.reasoning.supported.source, CapabilitySource::Unknown);
    }
}
