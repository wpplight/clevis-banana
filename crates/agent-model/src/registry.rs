use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{is_false, redacted_headers, ProviderConfig, ProviderKind};
use crate::egress::{EgressPolicyInfo, EgressStore};
use crate::error::ProviderError;
use crate::provider::{build_provider, build_provider_with_store, ChatProvider};
use crate::types::ChatRequest;
use serde_json::json;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSummary {
    pub name: String,
    pub kind: ProviderKind,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub has_api_key: bool,
    #[serde(default)]
    pub api_key_source: Option<String>,
    pub default: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_mock_test: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress: Option<EgressPolicyInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderListResponse {
    #[serde(default)]
    pub default_provider: Option<String>,
    pub providers: Vec<ProviderSummary>,
}

#[derive(Clone)]
struct RegisteredProvider {
    config: ProviderConfig,
    provider: Arc<dyn ChatProvider>,
}

/// Named provider routes built from plugin configuration.
#[derive(Clone)]
pub struct ProviderRegistry {
    default_name: String,
    providers: BTreeMap<String, RegisteredProvider>,
}

#[derive(Debug, Deserialize)]
struct RegistryFile {
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    providers: BTreeMap<String, ProviderConfig>,
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::mock()
    }
}

impl ProviderRegistry {
    pub fn mock() -> Self {
        let mut providers = BTreeMap::new();
        let config = ProviderConfig::default();
        let provider = build_provider(&config).expect("mock provider always builds");
        providers.insert("mock".to_string(), RegisteredProvider { config, provider });
        Self {
            default_name: "mock".to_string(),
            providers,
        }
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, ProviderError> {
        Self::from_json_with_store(bytes, None)
    }

    pub fn from_json_with_store(
        bytes: &[u8],
        store: Option<Arc<dyn EgressStore>>,
    ) -> Result<Self, ProviderError> {
        if bytes.iter().all(|byte| byte.is_ascii_whitespace()) {
            return Ok(Self::mock());
        }
        let value: Value = serde_json::from_slice(bytes).map_err(|error| {
            ProviderError::invalid_config(format!("provider config is not valid JSON: {error}"))
        })?;
        if value
            .as_object()
            .map(|object| object.contains_key("providers"))
            .unwrap_or(false)
        {
            let file: RegistryFile = serde_json::from_value(value).map_err(|error| {
                ProviderError::invalid_config(format!("invalid provider registry config: {error}"))
            })?;
            if file.providers.is_empty() {
                return Err(ProviderError::invalid_config(
                    "provider registry must contain at least one provider",
                ));
            }
            let default =
                match file.default {
                    Some(default) => default,
                    None if file.providers.len() == 1 => file
                        .providers
                        .keys()
                        .next()
                        .cloned()
                        .expect("non-empty providers"),
                    None => return Err(ProviderError::invalid_config(
                        "default provider must be specified when multiple providers are configured",
                    )),
                };
            return Self::from_configs_with_store(default, file.providers, store);
        }
        let config: ProviderConfig = serde_json::from_value(value).map_err(|error| {
            ProviderError::invalid_config(format!("invalid provider config: {error}"))
        })?;
        let name = if config.kind == ProviderKind::Mock {
            "mock".to_string()
        } else {
            "default".to_string()
        };
        let mut providers = BTreeMap::new();
        providers.insert(name.clone(), config);
        Self::from_configs_with_store(name, providers, store)
    }

    pub fn from_configs(
        default_name: String,
        configs: BTreeMap<String, ProviderConfig>,
    ) -> Result<Self, ProviderError> {
        Self::from_configs_with_store(default_name, configs, None)
    }

    pub fn from_configs_with_store(
        default_name: String,
        configs: BTreeMap<String, ProviderConfig>,
        store: Option<Arc<dyn EgressStore>>,
    ) -> Result<Self, ProviderError> {
        if configs.is_empty() {
            return Err(ProviderError::invalid_config(
                "provider registry must contain at least one provider",
            ));
        }
        if !configs.contains_key(&default_name) {
            return Err(ProviderError::invalid_config(format!(
                "default provider '{default_name}' is not configured"
            )));
        }
        let mut providers = BTreeMap::new();
        for (name, config) in configs {
            config.validate()?;
            let provider = build_provider_with_store(&config, store.clone())?;
            providers.insert(name, RegisteredProvider { config, provider });
        }
        Ok(Self {
            default_name,
            providers,
        })
    }

    pub fn default_provider(
        &self,
    ) -> Result<(&Arc<dyn ChatProvider>, &ProviderConfig), ProviderError> {
        let registered = self.providers.get(&self.default_name).ok_or_else(|| {
            ProviderError::invalid_config(format!(
                "default provider '{}' is not configured",
                self.default_name
            ))
        })?;
        Ok((&registered.provider, &registered.config))
    }

    pub fn resolve(
        &self,
        request: &ChatRequest,
    ) -> Result<(&Arc<dyn ChatProvider>, &ProviderConfig), ProviderError> {
        let name = request
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.default_name);
        let registered = self.providers.get(name).ok_or_else(|| {
            ProviderError::invalid_request(format!("unknown provider route: {name}"))
        })?;
        Ok((&registered.provider, &registered.config))
    }

    pub fn route_config(&self, name: &str) -> Result<&ProviderConfig, ProviderError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(ProviderError::invalid_request(
                "provider route name must not be empty",
            ));
        }
        self.providers
            .get(name)
            .map(|registered| &registered.config)
            .ok_or_else(|| {
                ProviderError::invalid_request(format!("unknown provider route: {name}"))
            })
    }

    pub fn ensure_ready(&self) -> Result<(), ProviderError> {
        for provider in self.providers.values() {
            provider.provider.ensure_ready()?;
        }
        Ok(())
    }

    pub fn default_kind(&self) -> ProviderKind {
        self.providers
            .get(&self.default_name)
            .map(|registered| registered.config.kind)
            .unwrap_or(ProviderKind::Mock)
    }

    pub fn default_name(&self) -> &str {
        &self.default_name
    }

    /// True only when the default route is the deterministic mock provider and
    /// the config explicitly opted in (isolated tests). Otherwise the UI must
    /// treat a mock route as "not configured".
    pub fn default_is_explicit_mock_test(&self) -> bool {
        self.providers
            .get(&self.default_name)
            .map(|registered| {
                registered.config.kind == ProviderKind::Mock && registered.config.allow_mock_test
            })
            .unwrap_or(false)
    }

    /// Redacted provider registry document suitable for UI configuration.
    /// API keys and sensitive header values are never serialized.
    pub fn redacted_config(&self) -> Value {
        let mut providers = serde_json::Map::new();
        for (name, registered) in &self.providers {
            let config = &registered.config;
            providers.insert(
                name.clone(),
                json!({
                    "kind": config.kind.as_str(),
                    "base_url": config.base_url,
                    "model": config.model,
                    "api_key_env": config.api_key_env,
                    "has_api_key": config.has_api_key(),
                    "api_key_source": config.api_key_source(),
                    "headers": redacted_headers(&config.headers),
                    "defaults": config.defaults,
                    "default_effort": config
                        .defaults
                        .reasoning
                        .as_ref()
                        .and_then(|reasoning| reasoning.effort.clone()),
                    "timeout_ms": config.timeout_ms,
                    "connect_timeout_ms": config.connect_timeout_ms,
                    "retry": config.retry,
                    "allow_mock_test": config.allow_mock_test,
                    "redaction_enabled": config.egress.enabled,
                }),
            );
        }
        json!({
            "default": self.default_name,
            "providers": providers,
        })
    }

    pub fn summaries(&self) -> ProviderListResponse {
        ProviderListResponse {
            default_provider: Some(self.default_name.clone()),
            providers: self
                .providers
                .iter()
                .map(|(name, registered)| ProviderSummary {
                    name: name.clone(),
                    kind: registered.config.kind,
                    base_url: registered.config.base_url.clone().or_else(|| {
                        registered
                            .config
                            .kind
                            .default_base_url()
                            .map(str::to_string)
                    }),
                    model: registered.config.model.clone(),
                    has_api_key: registered.config.has_api_key(),
                    api_key_source: Some(registered.config.api_key_source()),
                    default: name == &self.default_name,
                    allow_mock_test: registered.config.allow_mock_test,
                    egress: registered.provider.egress_info(),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_accepts_single_provider_and_registry_documents() {
        let single = ProviderRegistry::from_json(
            br#"{"kind":"openai_chat_completions","api_key_env":"UNUSED_KEY","model":"gpt-test"}"#,
        )
        .unwrap();
        assert_eq!(single.default_kind(), ProviderKind::OpenAiChatCompletions);
        let summaries = single.summaries();
        assert_eq!(summaries.default_provider.as_deref(), Some("default"));
        assert_eq!(summaries.providers.len(), 1);
        assert_eq!(
            summaries.providers[0].api_key_source.as_deref(),
            Some("missing")
        );

        let registry = ProviderRegistry::from_json(
            br#"{
                "default": "anth",
                "providers": {
                    "anth": {"kind":"anthropic","api_key":"config-key","model":"claude-test"},
                    "gem": {"kind":"gemini","api_key_env":"UNUSED_GEMINI","model":"gemini-test"}
                }
            }"#,
        )
        .unwrap();
        assert_eq!(registry.default_kind(), ProviderKind::AnthropicMessages);
        let request = ChatRequest {
            provider: Some("gem".into()),
            ..ChatRequest::default()
        };
        let (_, config) = registry.resolve(&request).unwrap();
        assert_eq!(config.kind, ProviderKind::GoogleGemini);
        let unknown = match registry.resolve(&ChatRequest {
            provider: Some("missing".into()),
            ..ChatRequest::default()
        }) {
            Err(error) => error,
            Ok(_) => panic!("unknown provider route should fail"),
        };
        assert_eq!(
            unknown.code,
            crate::error::ProviderErrorCode::InvalidRequest
        );
    }

    #[test]
    fn empty_config_defaults_to_deterministic_mock() {
        let registry = ProviderRegistry::from_json(b"").unwrap();
        assert_eq!(registry.default_kind(), ProviderKind::Mock);
        let summaries = registry.summaries();
        assert_eq!(
            summaries.providers[0].api_key_source.as_deref(),
            Some("not_required")
        );
    }
}
