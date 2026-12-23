use std::sync::Arc;

use agent_contracts::{ModelRequest, ModelResponse};
use agent_model::{
    discover_models, CancelToken, ChatRequest, ChatResponse, DiscoverRequest, DiscoverResponse,
    EgressStore, LlmProvider, MockProvider, ProviderError, ProviderKind, ProviderListResponse,
    ProviderLlmAdapter, ProviderRegistry,
};

pub struct ModelService {
    registry: ProviderRegistry,
    plan_provider: Arc<dyn LlmProvider>,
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
        })
    }

    pub fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        self.plan_provider.complete(request)
    }

    pub fn tokens(&self, request: &ModelRequest) -> Result<Vec<String>, ProviderError> {
        self.plan_provider.stream(request)
    }

    pub fn run(&self, request: ChatRequest) -> Result<ChatResponse, ProviderError> {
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
}
