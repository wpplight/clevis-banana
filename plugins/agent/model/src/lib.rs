#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;
mod service;
mod storage;

use std::sync::Arc;

use agent_contracts::{ModelRequest, ModelResponse};
use agent_model::{
    ChatRequest, ChatResponse, DiscoverRequest, DiscoverResponse, EgressStore, ProviderError,
    ProviderErrorCode, ProviderListResponse,
};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use serde_json::{json, Map as JsonMap, Value};
use service::ModelService;
use storage::{HostContextHandle, HostEgressStore};

const CONFIG_STORAGE_KEY: &str = "provider-registry.v1";
const PLUGIN_SOURCE_STORAGE_KEY: &str = "provider-registry.plugin-source.v1";

struct ModelPlugin {
    host: Arc<HostContextHandle>,
    store: Arc<dyn EgressStore>,
    service: ModelService,
    plugin_config: Vec<u8>,
    raw_config: Value,
    config_source: String,
    storage_loaded: bool,
}

fn stream_listener(host: Arc<HostContextHandle>) -> service::StreamListener {
    Arc::new(move |session_id, state| {
        let payload = match serde_json::to_vec(&json!({
            "session_id": session_id,
            "state": state,
        })) {
            Ok(payload) => payload,
            Err(_) => return,
        };
        let _ = host.invoke(
            rpc::imports::ui_agent_banana_state::PATH,
            rpc::imports::ui_agent_banana_state::STREAM_SET,
            payload,
        );
    })
}

fn is_blank(bytes: &[u8]) -> bool {
    bytes.iter().all(|byte| byte.is_ascii_whitespace())
}

fn provider_map_from_value(value: &Value) -> JsonMap<String, Value> {
    if let Some(providers) = value.get("providers").and_then(Value::as_object) {
        return providers.clone();
    }
    if value.get("kind").is_some() {
        let name = match value.get("kind").and_then(Value::as_str) {
            Some("mock") | None => "mock",
            Some(_) => "default",
        };
        let mut map = JsonMap::new();
        map.insert(name.to_string(), value.clone());
        return map;
    }
    JsonMap::new()
}

fn merge_provider(old: Option<&Value>, new: &Value) -> Value {
    let Some(old) = old.and_then(Value::as_object) else {
        return new.clone();
    };
    let Some(new_object) = new.as_object() else {
        return new.clone();
    };
    let mut merged = old.clone();
    for (key, value) in new_object {
        match key.as_str() {
            "api_key" => {
                let keep_old = match value {
                    Value::Null => true,
                    Value::String(text) => text.trim().is_empty() || text == "<redacted>",
                    _ => false,
                };
                if keep_old {
                    if let Some(old_key) = old.get("api_key") {
                        merged.insert("api_key".into(), old_key.clone());
                    }
                } else {
                    merged.insert("api_key".into(), value.clone());
                }
            }
            "egress" => match value.as_object() {
                Some(new_egress) => {
                    let mut merged_egress = old
                        .get("egress")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    for (name, egress_value) in new_egress {
                        merged_egress.insert(name.clone(), egress_value.clone());
                    }
                    merged.insert("egress".into(), Value::Object(merged_egress));
                }
                None => {
                    if let Some(old_egress) = old.get("egress") {
                        merged.insert("egress".into(), old_egress.clone());
                    }
                }
            },
            "headers" => match value.as_object() {
                Some(new_headers) => {
                    let old_headers = old.get("headers").and_then(Value::as_object);
                    let mut headers = JsonMap::new();
                    for (name, header_value) in new_headers {
                        let redacted = header_value
                            .as_str()
                            .map(|text| text == "<redacted>")
                            .unwrap_or(false);
                        if redacted {
                            if let Some(old_value) =
                                old_headers.and_then(|headers| headers.get(name))
                            {
                                headers.insert(name.clone(), old_value.clone());
                                continue;
                            }
                        }
                        headers.insert(name.clone(), header_value.clone());
                    }
                    merged.insert("headers".into(), Value::Object(headers));
                }
                None => {
                    if let Some(old_headers) = old.get("headers") {
                        merged.insert("headers".into(), old_headers.clone());
                    }
                }
            },
            _ => {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(merged)
}

fn merge_registry_config(old: &Value, new: &Value) -> Value {
    let old_providers = provider_map_from_value(old);
    let new_providers = provider_map_from_value(new);
    let mut merged_providers = JsonMap::new();
    for (name, config) in &new_providers {
        let merged = merge_provider(old_providers.get(name), config);
        merged_providers.insert(name.clone(), merged);
    }
    let default = new
        .get("default")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            if merged_providers.len() == 1 {
                merged_providers.keys().next().cloned()
            } else {
                old.get("default")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }
        });
    let mut document = JsonMap::new();
    if let Some(default) = default {
        document.insert("default".into(), Value::String(default));
    }
    document.insert("providers".into(), Value::Object(merged_providers));
    Value::Object(document)
}

fn parse_raw_config(bytes: &[u8]) -> Value {
    if is_blank(bytes) {
        return json!({"default": "mock", "providers": {"mock": {"kind": "mock"}}});
    }
    serde_json::from_slice(bytes).unwrap_or_else(|_| json!({}))
}

impl ModelPlugin {
    /// Reads the UI-persisted provider registry from /common/storage. This is
    /// called lazily from invoke/stream instead of the plugin constructor
    /// because host imports may not be ready while a generation is being built.
    fn ensure_storage_loaded(&mut self) {
        if self.storage_loaded {
            return;
        }
        self.storage_loaded = true;
        let stored_config = self.host.storage_get(CONFIG_STORAGE_KEY).ok().flatten();
        let stored_source = self
            .host
            .storage_get(PLUGIN_SOURCE_STORAGE_KEY)
            .ok()
            .flatten();
        let plugin_blank = is_blank(&self.plugin_config);
        let use_stored = match (&stored_config, &stored_source) {
            (Some(_), Some(source)) if source.as_slice() == self.plugin_config.as_slice() => true,
            (Some(_), _) if plugin_blank => true,
            _ => false,
        };
        if !use_stored {
            return;
        }
        let Some(bytes) = stored_config else {
            return;
        };
        if let Ok(service) = self.apply_config(&bytes) {
            self.raw_config = parse_raw_config(&bytes);
            self.service = service;
            self.config_source = "storage".into();
        }
    }

    fn config_get_response(&self) -> Value {
        json!({
            "source": self.config_source,
            "persisted": self.config_source == "storage",
            "config": self.service.redacted_config(),
            "explicit_mock_test": self.service.default_is_explicit_mock_test(),
        })
    }

    fn apply_config(&self, bytes: &[u8]) -> Result<ModelService, RpcError> {
        let mut service =
            ModelService::from_config_with_storage(bytes, Some(Arc::clone(&self.store)))
                .map_err(model_error)?;
        service.set_stream_listener(Some(stream_listener(Arc::clone(&self.host))));
        Ok(service)
    }

    fn save_config(&mut self, request: &[u8]) -> Result<Value, RpcError> {
        #[derive(serde::Deserialize)]
        struct ConfigSetInput {
            config: Value,
        }
        let input: ConfigSetInput = serde_json::from_slice(request)
            .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
        if !input.config.is_object() {
            return Err(RpcError::new("BAD_REQUEST", "config must be a JSON object"));
        }
        // Reject unknown-looking non-object provider entries before touching storage.
        let merged = merge_registry_config(&self.raw_config, &input.config);
        let bytes = serde_json::to_vec(&merged)
            .map_err(|error| RpcError::new("ENCODE", error.to_string()))?;
        let candidate = self.apply_config(&bytes)?;
        let stored = self
            .host
            .storage_put(CONFIG_STORAGE_KEY, &bytes)
            .map_err(|error| {
                RpcError::new(
                    "STORAGE_UNAVAILABLE",
                    format!("model config storage unavailable: {}", error.message),
                )
            })?;
        if !stored {
            return Err(RpcError::new(
                "STORAGE_UNAVAILABLE",
                "model config storage rejected the provider registry",
            ));
        }
        if !self.plugin_config.is_empty() {
            let source_saved = self
                .host
                .storage_put(PLUGIN_SOURCE_STORAGE_KEY, &self.plugin_config)
                .map_err(|error| {
                    RpcError::new(
                        "STORAGE_UNAVAILABLE",
                        format!("model config storage unavailable: {}", error.message),
                    )
                })?;
            if !source_saved {
                return Err(RpcError::new(
                    "STORAGE_UNAVAILABLE",
                    "model config storage rejected the plugin source marker",
                ));
            }
        }
        self.service = candidate;
        self.raw_config = merged;
        self.config_source = "storage".into();
        Ok(self.config_get_response())
    }

    /// Stores one clipboard image PNG under the model plugin's /common/storage
    /// mount (key `images/<key>`) and returns the stored metadata.
    fn image_store(&self, request: &[u8]) -> Result<Value, RpcError> {
        #[derive(serde::Deserialize)]
        struct ImageStoreInput {
            key: String,
            #[serde(default = "default_png_mime")]
            mime: String,
            data_base64: String,
        }
        fn default_png_mime() -> String {
            "image/png".to_string()
        }
        let input: ImageStoreInput = decode(request)?;
        let key = input.key.trim();
        if key.is_empty()
            || key.len() > 96
            || !key
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
            || key.contains("..")
        {
            return Err(RpcError::new("BAD_REQUEST", "invalid image key"));
        }
        if input.mime != "image/png" {
            return Err(RpcError::new(
                "BAD_REQUEST",
                "only image/png clipboard attachments are supported",
            ));
        }
        let bytes = agent_model::base64_decode(&input.data_base64).map_err(|error| {
            RpcError::new("BAD_REQUEST", format!("invalid image payload: {error}"))
        })?;
        const MAX_IMAGE_BYTES: usize = 96 * 1024;
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            return Err(RpcError::new(
                "BAD_REQUEST",
                format!("image must be 1..={MAX_IMAGE_BYTES} bytes"),
            ));
        }
        if !bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
            return Err(RpcError::new("BAD_REQUEST", "image is not a PNG payload"));
        }
        let stored = self
            .host
            .storage_put(&format!("images/{key}"), &bytes)
            .map_err(|error| {
                RpcError::new(
                    "STORAGE_UNAVAILABLE",
                    format!("image storage unavailable: {}", error.message),
                )
            })?;
        if !stored {
            return Err(RpcError::new(
                "STORAGE_UNAVAILABLE",
                "image storage rejected the attachment",
            ));
        }
        Ok(json!({"ok": true, "key": key, "mime": input.mime, "bytes": bytes.len()}))
    }

    /// Real provider connectivity probe used by the Models settings page.
    fn test_provider(&self, request: &[u8]) -> Result<Value, RpcError> {
        #[derive(serde::Deserialize, Default)]
        struct TestInput {
            #[serde(default)]
            provider: Option<String>,
            #[serde(default)]
            model: Option<String>,
        }
        let input: TestInput = if request.is_empty() {
            TestInput::default()
        } else {
            decode(request)?
        };
        let started = std::time::Instant::now();
        let chat = ChatRequest {
            provider: input.provider.clone(),
            model: input.model.clone(),
            messages: vec![agent_model::ChatMessage::user(
                "Reply with the single word: pong",
            )],
            max_tokens: Some(8),
            ..ChatRequest::default()
        };
        match self.service.test_connection(chat) {
            Ok(response) => Ok(json!({
                "ok": true,
                "latency_ms": started.elapsed().as_millis() as u64,
                "model": response.model,
                "preview": response.content.chars().take(120).collect::<String>(),
            })),
            Err(error) => Ok(json!({
                "ok": false,
                "latency_ms": started.elapsed().as_millis() as u64,
                "error": format!("{}: {}", error.code.as_str(), error.message),
            })),
        }
    }

    /// Resolves image bytes for every ChatMessage image part from the model
    /// plugin's /common/storage mount before provider request building.
    fn hydrate_images(&self, request: &mut ChatRequest) -> Result<(), RpcError> {
        for message in &mut request.messages {
            for image in &mut message.images {
                if image.data.is_some() {
                    continue;
                }
                let key = format!("images/{}", image.key);
                let bytes = self
                    .host
                    .storage_get(&key)
                    .map_err(|error| {
                        RpcError::new(
                            "STORAGE_UNAVAILABLE",
                            format!("image storage unavailable: {}", error.message),
                        )
                    })?
                    .ok_or_else(|| {
                        RpcError::new(
                            "MODEL_ERROR",
                            format!(
                                "INVALID_REQUEST: image {} was not found in /common/storage",
                                image.key
                            ),
                        )
                    })?;
                if bytes.is_empty() {
                    return Err(RpcError::new(
                        "MODEL_ERROR",
                        format!("INVALID_REQUEST: image {} is empty", image.key),
                    ));
                }
                image.data = Some(bytes);
            }
        }
        Ok(())
    }

    fn stream_state_response(&self, request: &[u8]) -> Result<Value, RpcError> {
        #[derive(serde::Deserialize)]
        struct StreamStateInput {
            #[serde(default)]
            session_id: String,
        }
        let input: StreamStateInput = if request.is_empty() {
            StreamStateInput {
                session_id: String::new(),
            }
        } else {
            serde_json::from_slice(request)
                .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?
        };
        Ok(json!({
            "state": self.service.stream_state(&input.session_id),
        }))
    }
}

fn model_error(error: ProviderError) -> RpcError {
    let code = if error.code == ProviderErrorCode::EgressFailed {
        "EGRESS_FAILED"
    } else {
        "MODEL_ERROR"
    };
    RpcError::new(code, format!("{}: {}", error.code.as_str(), error.message))
}

fn decode<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, RpcError> {
    serde_json::from_slice(payload).map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, RpcError> {
    serde_json::to_vec(value).map_err(|error| RpcError::new("ENCODE", error.to_string()))
}

impl Plugin for ModelPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 =
        clevis_plugin_sdk::clevis_abi::CAP_SYNC | clevis_plugin_sdk::clevis_abi::CAP_STREAM;

    fn new(host: HostContext, config: &[u8]) -> Result<Self, RpcError> {
        let host = Arc::new(HostContextHandle::new(host));
        let store: Arc<dyn EgressStore> = Arc::new(HostEgressStore::new(Arc::clone(&host)));
        let plugin_config = config.to_vec();
        let plugin_blank = is_blank(config);
        let active_bytes = if plugin_blank {
            Vec::new()
        } else {
            plugin_config.clone()
        };
        let mut service =
            ModelService::from_config_with_storage(&active_bytes, Some(Arc::clone(&store)))
                .map_err(|error| {
                    let code = if error.code == ProviderErrorCode::EgressFailed {
                        "EGRESS_FAILED"
                    } else {
                        "INVALID_CONFIG"
                    };
                    RpcError::new(code, format!("{}: {}", error.code.as_str(), error.message))
                })?;
        service.set_stream_listener(Some(stream_listener(Arc::clone(&host))));
        let raw_config = parse_raw_config(&active_bytes);
        Ok(Self {
            host,
            store,
            service,
            plugin_config,
            raw_config,
            config_source: if plugin_blank {
                "default".into()
            } else {
                "plugin".into()
            },
            storage_loaded: false,
        })
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_model::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-model interface"));
        }
        self.ensure_storage_loaded();
        match request.method.as_str() {
            method if method == rpc::provides::agent_model::COMPLETE => {
                let input: ModelRequest = decode(&request.payload)?;
                let response: ModelResponse = self.service.complete(&input).map_err(model_error)?;
                encode(&response)
            }
            method if method == rpc::provides::agent_model::RUN => {
                let mut input: ChatRequest = decode(&request.payload)?;
                self.hydrate_images(&mut input)?;
                let response: ChatResponse = self.service.run(input).map_err(model_error)?;
                encode(&response)
            }
            method if method == rpc::provides::agent_model::PROVIDERS => {
                let response: ProviderListResponse = self.service.providers();
                encode(&response)
            }
            method if method == rpc::provides::agent_model::DISCOVER => {
                let input: DiscoverRequest = decode(&request.payload)?;
                let response: DiscoverResponse =
                    self.service.discover(input).map_err(model_error)?;
                encode(&response)
            }
            method if method == rpc::provides::agent_model::CONFIG_GET => {
                encode(&self.config_get_response())
            }
            method if method == rpc::provides::agent_model::CONFIG_SET => {
                let response = self.save_config(&request.payload)?;
                encode(&response)
            }
            method if method == rpc::provides::agent_model::STREAM_STATE => {
                let response = self.stream_state_response(&request.payload)?;
                encode(&response)
            }
            method if method == rpc::provides::agent_model::IMAGE_STORE => {
                let response = self.image_store(&request.payload)?;
                encode(&response)
            }
            method if method == rpc::provides::agent_model::TEST => {
                let response = self.test_provider(&request.payload)?;
                encode(&response)
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-model method")),
        }
    }

    fn stream(&mut self, request: RpcRequest) -> Result<Vec<Vec<u8>>, RpcError> {
        if request.service != rpc::provides::agent_model::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-model interface"));
        }
        self.ensure_storage_loaded();
        match request.method.as_str() {
            method if method == rpc::provides::agent_model::TOKENS => {
                let input: ModelRequest = decode(&request.payload)?;
                let chunks = self.service.tokens(&input).map_err(model_error)?;
                Ok(chunks.into_iter().map(String::into_bytes).collect())
            }
            method if method == rpc::provides::agent_model::STREAM_CHAT => {
                let mut input: ChatRequest = decode(&request.payload)?;
                self.hydrate_images(&mut input)?;
                self.service.stream_chat(input).map_err(model_error)
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-model stream")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_config_preserves_stored_secret_and_redacted_view_hides_it() {
        let old = json!({
            "default": "a",
            "providers": {
                "a": {
                    "kind": "openai_chat_completions",
                    "model": "m1",
                    "api_key": "old-secret",
                    "headers": {"Authorization": "Bearer old-token", "X-Keep": "1"}
                }
            }
        });
        let new = json!({
            "default": "a",
            "providers": {
                "a": {
                    "kind": "openai_chat_completions",
                    "model": "m2",
                    "api_key": "<redacted>",
                    "headers": {"Authorization": "<redacted>", "X-New": "2"},
                    "defaults": {"reasoning": {"effort": "max"}}
                }
            }
        });
        let merged = merge_registry_config(&old, &new);
        assert_eq!(merged["providers"]["a"]["model"], "m2");
        assert_eq!(merged["providers"]["a"]["api_key"], "old-secret");
        assert_eq!(
            merged["providers"]["a"]["headers"]["Authorization"],
            "Bearer old-token"
        );
        assert_eq!(merged["providers"]["a"]["headers"]["X-New"], "2");
        assert_eq!(
            merged["providers"]["a"]["headers"].get("X-Keep"),
            None,
            "explicit header map replacement drops removed headers"
        );
        let bytes = serde_json::to_vec(&merged).unwrap();
        let service = ModelService::from_config(&bytes).unwrap();
        let redacted = service.redacted_config();
        let serialized = serde_json::to_string(&redacted).unwrap();
        assert!(!serialized.contains("old-secret"));
        assert!(!serialized.contains("Bearer old-token"));
        assert_eq!(
            redacted["providers"]["a"]["headers"]["Authorization"],
            "<redacted>"
        );
        assert_eq!(redacted["providers"]["a"]["model"], "m2");
        assert_eq!(redacted["providers"]["a"]["has_api_key"], true);
        assert_eq!(redacted["providers"]["a"]["api_key_source"], "config");
    }

    #[test]
    fn explicit_mock_test_flag_is_required_for_mock_routes() {
        let default = ModelService::from_config(b"").unwrap();
        assert!(default.default_is_explicit_mock_test() == false);
        assert_eq!(default.providers().providers[0].allow_mock_test, false);
        let explicit =
            ModelService::from_config(br#"{"kind":"mock","allow_mock_test":true}"#).unwrap();
        assert!(explicit.default_is_explicit_mock_test());
        assert_eq!(explicit.providers().providers[0].allow_mock_test, true);
    }
}

export_plugin!(ModelPlugin, "agent-model", "0.1.0");
