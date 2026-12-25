use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_contracts::{ModelRequest, ModelResponse};
use agent_model::{
    discover_models, CancelToken, ChatRequest, ChatResponse, DiscoverRequest, DiscoverResponse,
    EgressStore, LlmProvider, MockProvider, ProviderError, ProviderErrorCode, ProviderKind,
    ProviderListResponse, ProviderLlmAdapter, ProviderRegistry, Role, StreamEvent, TokenUsage,
};
use serde_json::{json, Value};

#[derive(Clone, Debug, Default)]
struct StreamToolCallSnapshot {
    index: usize,
    id: Option<String>,
    name: String,
    arguments: String,
}

struct StreamSnapshot {
    session_id: String,
    sequence: u64,
    phase: String,
    provider: String,
    provider_kind: String,
    model: String,
    effort: Option<String>,
    text: String,
    reasoning: String,
    usage: TokenUsage,
    ttft_ms: Option<u64>,
    elapsed_ms: u64,
    tokens_per_second: Option<f64>,
    cache_hit_percent: Option<f64>,
    tool_call_indices: HashSet<usize>,
    tool_call_count: usize,
    tool_calls: Vec<StreamToolCallSnapshot>,
    error_code: Option<String>,
    error_message: Option<String>,
}

impl StreamSnapshot {
    fn refresh_metrics(&mut self) {
        self.tool_call_count = self
            .tool_call_count
            .max(self.tool_call_indices.len())
            .max(self.tool_calls.len());
        self.tokens_per_second = if self.usage.output_tokens > 0 && self.elapsed_ms > 0 {
            let generation_ms = match self.ttft_ms {
                Some(ttft) => self.elapsed_ms.saturating_sub(ttft).max(1),
                None => self.elapsed_ms,
            };
            Some(self.usage.output_tokens as f64 / (generation_ms as f64 / 1000.0))
        } else {
            None
        };
        let cache_read = self.usage.cache_read_tokens;
        let cache_write = self.usage.cache_write_tokens;
        let input_total = self
            .usage
            .input_tokens
            .saturating_add(cache_read)
            .saturating_add(cache_write);
        self.cache_hit_percent = if (cache_read > 0 || cache_write > 0) && input_total > 0 {
            Some(cache_read as f64 / input_total as f64 * 100.0)
        } else {
            None
        };
    }

    fn to_json(&self) -> Value {
        json!({
            "session_id": self.session_id,
            "sequence": self.sequence,
            "phase": self.phase,
            "provider": self.provider,
            "provider_kind": self.provider_kind,
            "model": self.model,
            "effort": self.effort,
            "text": self.text,
            "reasoning": self.reasoning,
            "usage": self.usage,
            "total_tokens": self.usage.total(),
            "ttft_ms": self.ttft_ms,
            "elapsed_ms": self.elapsed_ms,
            "tokens_per_second": self.tokens_per_second,
            "cache_hit_percent": self.cache_hit_percent,
            "tool_call_count": self.tool_call_count,
            "tool_calls": self
                .tool_calls
                .iter()
                .map(|call| json!({
                    "index": call.index,
                    "id": call.id,
                    "name": call.name,
                    "arguments": call.arguments,
                }))
                .collect::<Vec<_>>(),
            "error": self.error_code.as_ref().map(|code| json!({
                "code": code,
                "message": self.error_message.clone().unwrap_or_default(),
            })),
            "updated_at_ms": now_ms(),
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn add_usage(base: &TokenUsage, current: &TokenUsage) -> TokenUsage {
    TokenUsage {
        input_tokens: base.input_tokens.saturating_add(current.input_tokens),
        output_tokens: base.output_tokens.saturating_add(current.output_tokens),
        total_tokens: match (base.total_tokens, current.total_tokens) {
            (None, None) => None,
            _ => Some(base.total().saturating_add(current.total())),
        },
        cache_read_tokens: base
            .cache_read_tokens
            .saturating_add(current.cache_read_tokens),
        cache_write_tokens: base
            .cache_write_tokens
            .saturating_add(current.cache_write_tokens),
        reasoning_tokens: base
            .reasoning_tokens
            .saturating_add(current.reasoning_tokens),
    }
}

pub type StreamListener = Arc<dyn Fn(&str, &Value) + Send + Sync>;

pub struct ModelService {
    registry: ProviderRegistry,
    plan_provider: Arc<dyn LlmProvider>,
    streams: Arc<Mutex<BTreeMap<String, StreamSnapshot>>>,
    stream_listener: Option<StreamListener>,
}

impl ModelService {
    #[cfg(test)]
    pub fn from_config(config: &[u8]) -> Result<Self, ProviderError> {
        Self::from_config_with_storage(config, None)
    }

    pub fn from_config_with_storage(
        config: &[u8],
        store: Option<Arc<dyn EgressStore>>,
    ) -> Result<Self, ProviderError> {
        let registry = ProviderRegistry::from_json_with_store(config, store)?;
        let (provider, provider_config) = registry.default_provider()?;
        let plan_provider: Arc<dyn LlmProvider> = if provider_config.kind == ProviderKind::Mock {
            Arc::new(MockProvider)
        } else {
            Arc::new(ProviderLlmAdapter::new(
                Arc::clone(provider),
                provider_config.clone(),
            ))
        };
        Ok(Self {
            registry,
            plan_provider,
            streams: Arc::new(Mutex::new(BTreeMap::new())),
            stream_listener: None,
        })
    }

    pub fn set_stream_listener(&mut self, listener: Option<StreamListener>) {
        self.stream_listener = listener;
    }

    pub fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        self.plan_provider.complete(request)
    }

    pub fn tokens(&self, request: &ModelRequest) -> Result<Vec<String>, ProviderError> {
        self.plan_provider.stream(request)
    }

    pub fn run(&self, request: ChatRequest) -> Result<ChatResponse, ProviderError> {
        let (provider, config) = self.registry.resolve(&request)?;
        let provider_name = request
            .provider
            .clone()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| self.registry.default_name().to_string());
        let model_id = request
            .model
            .clone()
            .map(|model| model.trim().to_string())
            .filter(|model| !model.is_empty())
            .or_else(|| config.model.clone())
            .unwrap_or_default();
        let effort = request
            .reasoning
            .as_ref()
            .and_then(|reasoning| reasoning.effort.clone())
            .or_else(|| {
                config
                    .defaults
                    .reasoning
                    .as_ref()
                    .and_then(|reasoning| reasoning.effort.clone())
            });
        let provider_kind = config.kind.as_str().to_string();
        let session_id = request
            .session_id
            .clone()
            .map(|session| session.trim().to_string())
            .filter(|session| !session.is_empty())
            .unwrap_or_else(|| "__default__".to_string());
        let continuation = request
            .messages
            .last()
            .map(|message| message.role == Role::Tool)
            .unwrap_or(false);
        let base_usage = {
            let streams = self
                .streams
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let previous = streams.get(&session_id);
            if continuation {
                previous
                    .filter(|snapshot| snapshot.phase == "completed")
                    .map(|snapshot| snapshot.usage.clone())
                    .unwrap_or_default()
            } else {
                TokenUsage::default()
            }
        };
        let started = Instant::now();
        {
            let mut streams = self
                .streams
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let sequence = streams
                .get(&session_id)
                .map(|snapshot| snapshot.sequence + 1)
                .unwrap_or(1);
            streams.insert(
                session_id.clone(),
                StreamSnapshot {
                    session_id: session_id.clone(),
                    sequence,
                    phase: "streaming".into(),
                    provider: provider_name,
                    provider_kind,
                    model: model_id,
                    effort,
                    text: String::new(),
                    reasoning: String::new(),
                    usage: base_usage.clone(),
                    ttft_ms: None,
                    elapsed_ms: 0,
                    tokens_per_second: None,
                    cache_hit_percent: None,
                    tool_call_indices: HashSet::new(),
                    tool_call_count: 0,
                    tool_calls: Vec::new(),
                    error_code: None,
                    error_message: None,
                },
            );
        }
        let streams = Arc::clone(&self.streams);
        let session_key = session_id.clone();
        let base = base_usage;
        let listener = self.stream_listener.clone();
        if let Some(listener) = &listener {
            let state = {
                let map = self
                    .streams
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                map.get(&session_id).map(StreamSnapshot::to_json)
            };
            if let Some(state) = state {
                listener(&session_id, &state);
            }
        }
        let mut last_emit: Option<Instant> = None;
        let mut result: Option<ChatResponse> = None;
        let mut callback = |event: StreamEvent| -> Result<(), ProviderError> {
            let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let mut map = streams.lock().unwrap_or_else(|error| error.into_inner());
            let Some(snapshot) = map.get_mut(&session_key) else {
                return Ok(());
            };
            snapshot.elapsed_ms = elapsed_ms;
            match event {
                StreamEvent::TextDelta { text, .. } => {
                    if snapshot.ttft_ms.is_none() && !text.is_empty() {
                        snapshot.ttft_ms = Some(elapsed_ms);
                    }
                    snapshot.text.push_str(&text);
                }
                StreamEvent::ReasoningDelta { text, .. } => {
                    if snapshot.ttft_ms.is_none() && !text.is_empty() {
                        snapshot.ttft_ms = Some(elapsed_ms);
                    }
                    snapshot.reasoning.push_str(&text);
                }
                StreamEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments_delta,
                } => {
                    if snapshot.ttft_ms.is_none()
                        && (id.is_some() || name.is_some() || !arguments_delta.is_empty())
                    {
                        snapshot.ttft_ms = Some(elapsed_ms);
                    }
                    snapshot.tool_call_indices.insert(index);
                    let slot = if let Some(slot) = snapshot
                        .tool_calls
                        .iter_mut()
                        .find(|call| call.index == index)
                    {
                        slot
                    } else {
                        snapshot.tool_calls.push(StreamToolCallSnapshot {
                            index,
                            ..StreamToolCallSnapshot::default()
                        });
                        snapshot.tool_calls.sort_by_key(|call| call.index);
                        snapshot
                            .tool_calls
                            .iter_mut()
                            .find(|call| call.index == index)
                            .expect("inserted tool call slot")
                    };
                    if let Some(id) = id {
                        if !id.is_empty() && slot.id.is_none() {
                            slot.id = Some(id);
                        }
                    }
                    if let Some(name) = name {
                        if !name.is_empty() {
                            slot.name.push_str(&name);
                        }
                    }
                    slot.arguments.push_str(&arguments_delta);
                }
                StreamEvent::Usage { usage } => {
                    snapshot.usage = add_usage(&base, &usage);
                }
                StreamEvent::Finish {
                    usage, response, ..
                } => {
                    snapshot.usage = add_usage(&base, &usage);
                    if snapshot.text.is_empty() && !response.content.is_empty() {
                        snapshot.text = response.content.clone();
                    }
                    if snapshot.reasoning.is_empty() {
                        if let Some(reasoning) = &response.reasoning {
                            snapshot.reasoning = reasoning.clone();
                        }
                    }
                    snapshot.tool_call_count =
                        snapshot.tool_call_count.max(response.tool_calls.len());
                    if snapshot.tool_calls.is_empty() && !response.tool_calls.is_empty() {
                        snapshot.tool_calls = response
                            .tool_calls
                            .iter()
                            .enumerate()
                            .map(|(index, call)| StreamToolCallSnapshot {
                                index,
                                id: Some(call.id.clone()),
                                name: call.name.clone(),
                                arguments: call
                                    .arguments_json
                                    .clone()
                                    .unwrap_or_else(|| call.arguments.to_string()),
                            })
                            .collect();
                    }
                    snapshot.phase = "completed".into();
                    result = Some(response);
                }
            }
            snapshot.refresh_metrics();
            let terminal = snapshot.phase != "streaming";
            let should_emit = terminal
                || last_emit
                    .map(|instant| instant.elapsed() >= Duration::from_millis(50))
                    .unwrap_or(true);
            let state = if should_emit {
                Some(snapshot.to_json())
            } else {
                None
            };
            drop(map);
            if let (Some(listener), Some(state)) = (&listener, state) {
                last_emit = Some(Instant::now());
                listener(&session_key, &state);
            }
            Ok(())
        };
        let outcome = provider.stream(&request, &CancelToken::new(), &mut callback);
        let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let mut map = self
            .streams
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let snapshot = map.get_mut(&session_id);
        match (&outcome, snapshot) {
            (Ok(response), Some(snapshot)) => {
                snapshot.elapsed_ms = elapsed_ms;
                snapshot.usage = add_usage(&base, &response.usage);
                if !response.content.is_empty() {
                    snapshot.text = response.content.clone();
                }
                if snapshot.reasoning.is_empty() {
                    if let Some(reasoning) = &response.reasoning {
                        snapshot.reasoning = reasoning.clone();
                    }
                }
                snapshot.tool_call_count = snapshot.tool_call_count.max(response.tool_calls.len());
                if snapshot.tool_calls.is_empty() && !response.tool_calls.is_empty() {
                    snapshot.tool_calls = response
                        .tool_calls
                        .iter()
                        .enumerate()
                        .map(|(index, call)| StreamToolCallSnapshot {
                            index,
                            id: Some(call.id.clone()),
                            name: call.name.clone(),
                            arguments: call
                                .arguments_json
                                .clone()
                                .unwrap_or_else(|| call.arguments.to_string()),
                        })
                        .collect();
                }
                snapshot.phase = "completed".into();
                snapshot.error_code = None;
                snapshot.error_message = None;
                snapshot.refresh_metrics();
            }
            (Err(error), Some(snapshot)) => {
                snapshot.elapsed_ms = elapsed_ms;
                snapshot.phase = if error.code == ProviderErrorCode::Cancelled {
                    "cancelled".into()
                } else {
                    "error".into()
                };
                snapshot.error_code = Some(error.code.as_str().to_string());
                snapshot.error_message = Some(error.message.clone());
                snapshot.refresh_metrics();
            }
            _ => {}
        }
        let final_state = map.get(&session_id).map(StreamSnapshot::to_json);
        drop(map);
        if let (Some(listener), Some(state)) = (&listener, final_state) {
            listener(&session_id, &state);
        }
        outcome
    }

    pub fn stream_state(&self, session_id: &str) -> Option<Value> {
        self.streams
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(session_id)
            .map(StreamSnapshot::to_json)
    }

    pub fn default_is_explicit_mock_test(&self) -> bool {
        self.registry.default_is_explicit_mock_test()
    }

    pub fn redacted_config(&self) -> Value {
        self.registry.redacted_config()
    }

    /// Runs a minimal non-streaming completion against a provider route for
    /// the settings page connectivity check. Does not emit stream snapshots.
    pub fn test_connection(&self, request: ChatRequest) -> Result<ChatResponse, ProviderError> {
        let (provider, _) = self.registry.resolve(&request)?;
        provider.complete(&request, &CancelToken::new())
    }

    pub fn stream_chat(&self, request: ChatRequest) -> Result<Vec<Vec<u8>>, ProviderError> {
        let (provider, _) = self.registry.resolve(&request)?;
        let mut events = Vec::new();
        provider.stream(&request, &CancelToken::new(), &mut |event| {
            let bytes = serde_json::to_vec(&event).map_err(|error| {
                ProviderError::invalid_request(format!("failed to encode stream event: {error}"))
            })?;
            events.push(bytes);
            Ok(())
        })?;
        Ok(events)
    }

    #[allow(dead_code)]
    pub fn ensure_ready(&self) -> Result<(), ProviderError> {
        self.registry.ensure_ready()
    }

    pub fn providers(&self) -> ProviderListResponse {
        self.registry.summaries()
    }

    pub fn discover(&self, request: DiscoverRequest) -> Result<DiscoverResponse, ProviderError> {
        discover_models(&self.registry, request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_model::{ChatMessage, MemoryEgressStore, ProviderErrorCode};

    fn mock_request(goal: &str) -> ModelRequest {
        ModelRequest {
            goal: goal.into(),
            history: Vec::new(),
            elements: Vec::new(),
            tools: Vec::new(),
            session_id: None,
            preset: Default::default(),
        }
    }

    #[test]
    fn default_config_keeps_deterministic_mock_plan_and_stream() {
        let service = ModelService::from_config(&[]).unwrap();
        let response = service.complete(&mock_request("click banana")).unwrap();
        assert_eq!(
            response.plan.actions,
            vec![agent_contracts::AgentAction::click("banana.button")]
        );
        let chunks = service.tokens(&mock_request("click banana")).unwrap();
        assert!(!chunks.is_empty());
        let providers = service.providers();
        assert_eq!(providers.default_provider.as_deref(), Some("mock"));
        assert_eq!(providers.providers[0].kind, ProviderKind::Mock);
    }

    #[test]
    fn mock_chat_run_and_stream_expose_generic_contract() {
        let service = ModelService::from_config(&[]).unwrap();
        let request = ChatRequest {
            messages: vec![ChatMessage::user("hello")],
            ..ChatRequest::default()
        };
        let response = service.run(request.clone()).unwrap();
        assert_eq!(response.content, "mock: hello");
        let events = service.stream_chat(request).unwrap();
        assert!(!events.is_empty());
        let decoded = events
            .iter()
            .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
            .collect::<Vec<_>>();
        assert!(decoded.iter().any(|event| event["type"] == "text_delta"));
        assert!(decoded.iter().any(|event| event["type"] == "finish"));
    }

    #[test]
    fn configured_registry_lists_routes_without_secrets() {
        let config = br#"{
            "default": "openai",
            "providers": {
                "openai": {"kind":"openai_chat_completions","api_key_env":"AGENT_MODEL_UNSET_KEY","model":"gpt-test"},
                "anthropic": {"kind":"anthropic_messages","api_key":"config-secret","model":"claude-test"},
                "gemini": {"kind":"google_gemini","api_key_env":"AGENT_MODEL_UNSET_GEMINI","model":"gemini-test"}
            }
        }"#;
        let service = ModelService::from_config(config).unwrap();
        let providers = service.providers();
        assert_eq!(providers.default_provider.as_deref(), Some("openai"));
        assert_eq!(providers.providers.len(), 3);
        let openai = providers
            .providers
            .iter()
            .find(|item| item.name == "openai")
            .unwrap();
        assert_eq!(openai.kind, ProviderKind::OpenAiChatCompletions);
        assert!(!openai.has_api_key);
        assert_eq!(openai.api_key_source.as_deref(), Some("missing"));
        let anthropic = providers
            .providers
            .iter()
            .find(|item| item.name == "anthropic")
            .unwrap();
        assert!(anthropic.has_api_key);
        assert_eq!(anthropic.api_key_source.as_deref(), Some("config"));
        let serialized = serde_json::to_string(&providers).unwrap();
        assert!(!serialized.contains("config-secret"));

        let unknown = service
            .run(ChatRequest {
                provider: Some("missing".into()),
                ..ChatRequest::default()
            })
            .unwrap_err();
        assert_eq!(unknown.code, ProviderErrorCode::InvalidRequest);
    }

    #[test]
    fn discover_route_without_model_uses_models_endpoint() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let body = r#"{"object":"list","data":[{"id":"gpt-5"}]}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        let config = format!(
            r#"{{"default":"route","providers":{{"route":{{"kind":"openai_responses","base_url":"http://{}/v1","api_key":"sk-test"}}}}}}"#,
            address
        );
        let service = ModelService::from_config(config.as_bytes()).unwrap();
        let response = service
            .discover(DiscoverRequest {
                provider: Some("route".into()),
                ..DiscoverRequest::default()
            })
            .unwrap();
        assert_eq!(response.protocol, ProviderKind::OpenAiResponses);
        assert_eq!(response.models[0].id, "gpt-5");
        let _ = handle.join();
    }

    #[test]
    fn egress_enabled_requires_storage_and_exposes_policy_without_secrets() {
        let config = br#"{
            "kind": "openai_chat_completions",
            "api_key": "sk-config-secret",
            "model": "gpt-test",
            "egress": {
                "enabled": true,
                "policy_version": "p1",
                "session_scope": "s1",
                "salt": "salt-secret",
                "literal_terms": ["TERM_SECRET"],
                "allowlist": ["ALLOW_SECRET"],
                "replacement_format": "[R:{kind}:{digest}]",
                "matching": {"case_sensitive": true, "normalization": "none"}
            }
        }"#;
        let error = match ModelService::from_config(config) {
            Err(error) => error,
            Ok(_) => panic!("egress enabled without storage must fail"),
        };
        assert_eq!(error.code, ProviderErrorCode::EgressFailed);

        let store = Arc::new(MemoryEgressStore::new());
        let service = ModelService::from_config_with_storage(config, Some(store.clone())).unwrap();
        let providers = service.providers();
        let egress = providers.providers[0].egress.as_ref().unwrap();
        assert!(egress.enabled);
        assert_eq!(egress.policy_version, "p1");
        assert!(egress.policy_fingerprint.is_some());
        assert!(egress.session_scope_hash.is_some());
        service.ensure_ready().unwrap();
        assert!(!store.is_empty());
        let serialized = serde_json::to_string(&providers).unwrap();
        for secret in [
            "sk-config-secret",
            "salt-secret",
            "TERM_SECRET",
            "ALLOW_SECRET",
        ] {
            assert!(!serialized.contains(secret), "summary leaked {secret}");
        }
    }

    #[test]
    fn invalid_config_and_unknown_kind_fail_closed() {
        let error = match ModelService::from_config(br#"{"kind":"bedrock"}"#) {
            Err(error) => error,
            Ok(_) => panic!("unknown provider kind should fail"),
        };
        assert_eq!(error.code, ProviderErrorCode::InvalidConfig);

        let error =
            match ModelService::from_config(br#"{"kind":"openai","base_url":"ftp://invalid"}"#) {
                Err(error) => error,
                Ok(_) => panic!("invalid base_url should fail validation"),
            };
        assert_eq!(error.code, ProviderErrorCode::InvalidConfig);

        // A route without a selected model may still load so discovery can run first.
        let service = ModelService::from_config(br#"{"kind":"openai"}"#).unwrap();
        let error = service
            .run(ChatRequest {
                messages: vec![ChatMessage::user("hi")],
                ..ChatRequest::default()
            })
            .unwrap_err();
        assert_eq!(error.code, ProviderErrorCode::InvalidConfig);
    }

    #[test]
    fn live_stream_state_exposes_partial_text_then_final_telemetry() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 8192];
            let _ = stream.read(&mut buffer);
            let headers =
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            stream.write_all(headers.as_bytes()).unwrap();
            stream.flush().unwrap();
            let first = r#"{"id":"slow-1","object":"chat.completion.chunk","model":"slow","choices":[{"index":0,"delta":{"role":"assistant","content":"Hel"},"finish_reason":null}]}"#;
            stream
                .write_all(format!("data: {first}\n\n").as_bytes())
                .unwrap();
            stream.flush().unwrap();
            std::thread::sleep(Duration::from_millis(250));
            let second = r#"{"id":"slow-1","object":"chat.completion.chunk","model":"slow","choices":[{"index":0,"delta":{"content":"lo"},"finish_reason":null}]}"#;
            stream
                .write_all(format!("data: {second}\n\n").as_bytes())
                .unwrap();
            let last = r#"{"id":"slow-1","object":"chat.completion.chunk","model":"slow","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}"#;
            stream
                .write_all(format!("data: {last}\n\ndata: [DONE]\n\n").as_bytes())
                .unwrap();
            stream.flush().unwrap();
        });
        let config = format!(
            r#"{{"kind":"openai_chat_completions","base_url":"http://{}/v1","api_key":"test-key","model":"slow"}}"#,
            address
        );
        let mut service = ModelService::from_config(config.as_bytes()).unwrap();
        let emitted: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        {
            let emitted = Arc::clone(&emitted);
            service.set_stream_listener(Some(Arc::new(move |_session, state| {
                let text = state
                    .get("text")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                emitted.lock().unwrap().push(text.to_string());
            })));
        }
        let streams = Arc::clone(&service.streams);
        let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let poller = {
            let streams = Arc::clone(&streams);
            let observed = Arc::clone(&observed);
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < deadline {
                    let map = streams.lock().unwrap();
                    if let Some(snapshot) = map.get("s-stream") {
                        if snapshot.phase == "streaming" && snapshot.text == "Hel" {
                            observed.store(true, std::sync::atomic::Ordering::SeqCst);
                            return;
                        }
                    }
                    drop(map);
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        let response = service
            .run(ChatRequest {
                messages: vec![ChatMessage::user("hi")],
                session_id: Some("s-stream".into()),
                ..ChatRequest::default()
            })
            .unwrap();
        poller.join().unwrap();
        server.join().unwrap();
        assert!(
            observed.load(std::sync::atomic::Ordering::SeqCst),
            "stream state never exposed partial text while streaming"
        );
        assert_eq!(response.content, "Hello");
        let final_state = service.stream_state("s-stream").unwrap();
        assert_eq!(final_state["phase"], "completed");
        assert_eq!(final_state["text"], "Hello");
        assert_eq!(final_state["usage"]["output_tokens"], 2);
        assert_eq!(final_state["usage"]["input_tokens"], 5);
        assert_eq!(final_state["total_tokens"], 7);
        assert!(final_state["ttft_ms"].is_number());
        assert!(final_state["tokens_per_second"].as_f64().unwrap() > 0.0);
        let emitted = emitted.lock().unwrap();
        assert!(
            emitted.iter().any(|text| text == "Hel"),
            "listener never received the partial stream snapshot: {emitted:?}"
        );
        assert!(
            emitted.iter().any(|text| text == "Hello"),
            "listener never received the final stream snapshot: {emitted:?}"
        );
    }

    #[test]
    fn live_stream_state_emits_incremental_reasoning_text_and_tool_call_deltas() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 8192];
            let _ = stream.read(&mut buffer);
            let headers =
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            stream.write_all(headers.as_bytes()).unwrap();
            stream.flush().unwrap();
            let chunks = [
                r#"{"id":"sse-1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"Think "},"finish_reason":null}]}"#,
                r#"{"id":"sse-1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"reasoning_content":"more"},"finish_reason":null}]}"#,
                r#"{"id":"sse-1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"content":"Hel"},"finish_reason":null}]}"#,
                r#"{"id":"sse-1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"content":"lo"},"finish_reason":null}]}"#,
                r#"{"id":"sse-1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"list","arguments":"{\"tar"}}]},"finish_reason":null}]}"#,
                r#"{"id":"sse-1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"get\":\"x\"}"}}]},"finish_reason":null}]}"#,
                r#"{"id":"sse-1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":7,"completion_tokens":5,"total_tokens":12}}"#,
            ];
            for chunk in chunks {
                stream
                    .write_all(format!("data: {chunk}\n\n").as_bytes())
                    .unwrap();
                stream.flush().unwrap();
                std::thread::sleep(Duration::from_millis(90));
            }
            stream.write_all(b"data: [DONE]\n\n").unwrap();
            stream.flush().unwrap();
        });
        let config = format!(
            r#"{{"kind":"openai_chat_completions","base_url":"http://{}/v1","api_key":"test-key","model":"m"}}"#,
            address
        );
        let mut service = ModelService::from_config(config.as_bytes()).unwrap();
        let emitted: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        {
            let emitted = Arc::clone(&emitted);
            service.set_stream_listener(Some(Arc::new(move |_session, state| {
                emitted.lock().unwrap().push(state.clone());
            })));
        }
        let response = service
            .run(ChatRequest {
                messages: vec![ChatMessage::user("hi")],
                session_id: Some("s-reason".into()),
                ..ChatRequest::default()
            })
            .unwrap();
        server.join().unwrap();
        assert_eq!(response.content, "Hello");
        assert_eq!(response.reasoning.as_deref(), Some("Think more"));
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].id, "call_1");
        assert_eq!(response.tool_calls[0].name, "list");
        assert_eq!(response.tool_calls[0].arguments, json!({"target": "x"}));

        let frames = emitted.lock().unwrap();
        let streaming_reasoning: Vec<usize> = frames
            .iter()
            .filter(|state| state["phase"] == "streaming")
            .filter_map(|state| state["reasoning"].as_str().map(str::len))
            .collect();
        assert!(
            streaming_reasoning.iter().any(|len| *len == "Think ".len()),
            "missing first reasoning delta frame: {streaming_reasoning:?}"
        );
        assert!(
            streaming_reasoning
                .iter()
                .any(|len| *len == "Think more".len()),
            "missing second reasoning delta frame: {streaming_reasoning:?}"
        );
        let streaming_text: Vec<usize> = frames
            .iter()
            .filter(|state| state["phase"] == "streaming")
            .filter_map(|state| state["text"].as_str().map(str::len))
            .collect();
        assert!(
            streaming_text.contains(&"Hel".len()) && streaming_text.contains(&"Hello".len()),
            "missing incremental text frames: {streaming_text:?}"
        );
        let partial_tool = frames
            .iter()
            .filter(|state| state["phase"] == "streaming")
            .find(|state| {
                state["tool_calls"]
                    .as_array()
                    .map(|calls| {
                        calls.first().is_some_and(|call| {
                            call["name"] == "list"
                                && call["arguments"]
                                    .as_str()
                                    .is_some_and(|args| args.contains("tar"))
                        })
                    })
                    .unwrap_or(false)
            });
        assert!(
            partial_tool.is_some(),
            "missing partial tool call frame: {frames:?}"
        );
        let final_state = service.stream_state("s-reason").unwrap();
        assert_eq!(final_state["phase"], "completed");
        assert_eq!(final_state["reasoning"], "Think more");
        assert_eq!(final_state["text"], "Hello");
        assert_eq!(final_state["tool_call_count"], 1);
        assert_eq!(final_state["tool_calls"][0]["id"], "call_1");
        assert_eq!(final_state["tool_calls"][0]["name"], "list");
        assert_eq!(
            final_state["tool_calls"][0]["arguments"],
            "{\"target\":\"x\"}"
        );
    }
}
