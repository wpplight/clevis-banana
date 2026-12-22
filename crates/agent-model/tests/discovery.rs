mod support;

use std::collections::BTreeMap;

use agent_model::{
    discover_models, CapabilitySource, DiscoverRequest, ModelCapabilityOverride, ProviderErrorCode,
    ProviderKind, ProviderRegistry, SecretString, ThinkingBudgetRange,
};
use serde_json::json;
use support::{MockResponse, MockServer};

fn find_model<'a>(
    response: &'a agent_model::DiscoverResponse,
    id: &str,
) -> &'a agent_model::DiscoveredModel {
    response
        .models
        .iter()
        .find(|model| model.id == id)
        .unwrap_or_else(|| panic!("model {id} not found"))
}

#[test]
fn openai_discovery_paginates_and_merges_catalog_list_and_override() {
    let server = MockServer::start(|request, _index| {
        if request.path == "/v1/models" {
            MockResponse::json(
                200,
                json!({
                    "object": "list",
                    "data": [
                        {
                            "id": "gpt-5",
                            "owned_by": "openai",
                            "context_length": 999999,
                            "capabilities": {
                                "tool_calling": true,
                                "structured_output": true,
                                "vision": true
                            },
                            "supported_parameters": ["tools", "response_format"],
                            "reasoning_efforts": ["low", "high"]
                        },
                        {"id": "custom-unknown-model"}
                    ],
                    "has_more": true,
                    "last_id": "custom-unknown-model"
                }),
            )
        } else if request
            .path
            .starts_with("/v1/models?after=custom-unknown-model")
        {
            MockResponse::json(
                200,
                json!({
                    "object": "list",
                    "data": [{"id": "gpt-4.1", "context_window": 111111}],
                    "has_more": false
                }),
            )
        } else {
            MockResponse::json(
                404,
                json!({"error": {"message": "unexpected path", "type": "invalid_request_error"}}),
            )
        }
    });
    let request = DiscoverRequest {
        base_url: Some(format!("{}/v1", server.base_url)),
        api_key: Some(SecretString::new("sk-test")),
        protocol: Some(ProviderKind::OpenAiChatCompletions),
        capability_overrides: BTreeMap::from([(
            "gpt-5".to_string(),
            ModelCapabilityOverride {
                context_window: Some(777_777),
                thinking_budget: Some(ThinkingBudgetRange {
                    min_tokens: 1024,
                    max_tokens: 8192,
                }),
                ..ModelCapabilityOverride::default()
            },
        )]),
        ..DiscoverRequest::default()
    };
    let response = discover_models(&ProviderRegistry::mock(), request).unwrap();
    assert_eq!(response.protocol, ProviderKind::OpenAiChatCompletions);
    assert_eq!(response.models.len(), 3);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/v1/models");
    assert!(requests[1]
        .path
        .starts_with("/v1/models?after=custom-unknown-model"));
    assert_eq!(
        requests[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-test")
    );

    let gpt5 = find_model(&response, "gpt-5");
    assert_eq!(gpt5.capabilities.context_window.value, Some(777_777));
    assert_eq!(
        gpt5.capabilities.context_window.source,
        CapabilitySource::Override
    );
    assert_eq!(gpt5.capabilities.max_output_tokens.value, Some(128_000));
    assert_eq!(
        gpt5.capabilities.max_output_tokens.source,
        CapabilitySource::Catalog
    );
    assert_eq!(gpt5.capabilities.tool_calling.value, Some(true));
    assert_eq!(
        gpt5.capabilities.tool_calling.source,
        CapabilitySource::List
    );
    assert_eq!(gpt5.capabilities.structured_output.value, Some(true));
    assert_eq!(
        gpt5.capabilities.structured_output.source,
        CapabilitySource::List
    );
    assert_eq!(gpt5.capabilities.vision.value, Some(true));
    assert_eq!(gpt5.capabilities.vision.source, CapabilitySource::List);
    assert_eq!(gpt5.capabilities.reasoning.supported.value, Some(true));
    assert_eq!(
        gpt5.capabilities.reasoning.supported.source,
        CapabilitySource::List
    );
    assert_eq!(
        gpt5.capabilities.reasoning.efforts.value,
        Some(vec!["low".to_string(), "high".to_string()])
    );
    assert_eq!(
        gpt5.capabilities.reasoning.efforts.source,
        CapabilitySource::List
    );
    assert_eq!(
        gpt5.capabilities.reasoning.thinking_budget.value,
        Some(ThinkingBudgetRange {
            min_tokens: 1024,
            max_tokens: 8192
        })
    );
    assert_eq!(
        gpt5.capabilities.reasoning.thinking_budget.source,
        CapabilitySource::Override
    );
    assert_eq!(
        gpt5.capabilities.input_modalities.value,
        Some(vec!["text".to_string(), "image".to_string()])
    );
    assert_eq!(
        gpt5.capabilities.input_modalities.source,
        CapabilitySource::Catalog
    );

    let unknown = find_model(&response, "custom-unknown-model");
    assert_eq!(unknown.capabilities.context_window.value, None);
    assert_eq!(
        unknown.capabilities.context_window.source,
        CapabilitySource::Unknown
    );
    assert_eq!(unknown.capabilities.tool_calling.value, None);
    assert_eq!(
        unknown.capabilities.tool_calling.source,
        CapabilitySource::Unknown
    );
    assert_eq!(unknown.capabilities.reasoning.supported.value, None);
    assert_eq!(
        unknown.capabilities.reasoning.supported.source,
        CapabilitySource::Unknown
    );

    let gpt41 = find_model(&response, "gpt-4.1");
    assert_eq!(gpt41.capabilities.context_window.value, Some(111_111));
    assert_eq!(
        gpt41.capabilities.context_window.source,
        CapabilitySource::List
    );
    assert_eq!(gpt41.capabilities.max_output_tokens.value, Some(32_768));
    assert_eq!(
        gpt41.capabilities.max_output_tokens.source,
        CapabilitySource::Catalog
    );
    assert_eq!(gpt41.capabilities.reasoning.supported.value, Some(false));
    assert_eq!(
        gpt41.capabilities.reasoning.supported.source,
        CapabilitySource::Catalog
    );
    assert_eq!(gpt41.capabilities.reasoning.efforts.value, Some(Vec::new()));
    assert_eq!(
        gpt41.capabilities.reasoning.efforts.source,
        CapabilitySource::Catalog
    );

    let serialized = serde_json::to_string(&response).unwrap();
    assert!(!serialized.contains("sk-test"));
}

#[test]
fn anthropic_discovery_uses_models_endpoint_headers_and_pagination() {
    let env_name = format!("AGENT_MODEL_DISCOVERY_ANTHROPIC_{}", std::process::id());
    std::env::set_var(&env_name, "sk-ant-env");
    let server = MockServer::start(|request, _index| {
        if request.path == "/v1/models" {
            MockResponse::json(
                200,
                json!({
                    "data": [
                        {
                            "type": "model",
                            "id": "claude-sonnet-4-6",
                            "display_name": "Claude Sonnet 4.6",
                            "capabilities": {
                                "thinking": {"supported": true, "efforts": ["low", "medium", "high"]},
                                "image_input": {"supported": true},
                                "tool_use": {"supported": true},
                                "structured_outputs": {"supported": true}
                            }
                        },
                        {"type": "model", "id": "claude-custom"}
                    ],
                    "has_more": true,
                    "last_id": "claude-custom"
                }),
            )
        } else if request
            .path
            .starts_with("/v1/models?after_id=claude-custom")
        {
            MockResponse::json(
                200,
                json!({
                    "data": [{"type": "model", "id": "claude-opus-4-6"}],
                    "has_more": false
                }),
            )
        } else {
            MockResponse::json(
                404,
                json!({"error": {"message": "unexpected path", "type": "invalid_request_error"}}),
            )
        }
    });
    let request = DiscoverRequest {
        base_url: Some(server.base_url.clone()),
        api_key_env: Some(env_name.clone()),
        protocol: Some(ProviderKind::AnthropicMessages),
        ..DiscoverRequest::default()
    };
    let response = discover_models(&ProviderRegistry::mock(), request).unwrap();
    std::env::remove_var(&env_name);
    assert_eq!(response.protocol, ProviderKind::AnthropicMessages);
    assert_eq!(response.models.len(), 3);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/v1/models");
    assert_eq!(
        requests[0].headers.get("x-api-key").map(String::as_str),
        Some("sk-ant-env")
    );
    assert_eq!(
        requests[0]
            .headers
            .get("anthropic-version")
            .map(String::as_str),
        Some("2023-06-01")
    );
    assert!(requests[1]
        .path
        .starts_with("/v1/models?after_id=claude-custom"));

    let sonnet = find_model(&response, "claude-sonnet-4-6");
    assert_eq!(sonnet.display_name.as_deref(), Some("Claude Sonnet 4.6"));
    assert_eq!(sonnet.capabilities.context_window.value, Some(1_000_000));
    assert_eq!(
        sonnet.capabilities.context_window.source,
        CapabilitySource::Catalog
    );
    assert_eq!(sonnet.capabilities.max_output_tokens.value, Some(128_000));
    assert_eq!(sonnet.capabilities.reasoning.supported.value, Some(true));
    assert_eq!(
        sonnet.capabilities.reasoning.supported.source,
        CapabilitySource::List
    );
    assert_eq!(
        sonnet.capabilities.reasoning.efforts.value,
        Some(vec![
            "low".to_string(),
            "medium".to_string(),
            "high".to_string()
        ])
    );
    assert_eq!(
        sonnet.capabilities.reasoning.efforts.source,
        CapabilitySource::List
    );
    assert_eq!(sonnet.capabilities.vision.value, Some(true));
    assert_eq!(sonnet.capabilities.vision.source, CapabilitySource::List);
    assert_eq!(sonnet.capabilities.tool_calling.value, Some(true));
    assert_eq!(
        sonnet.capabilities.tool_calling.source,
        CapabilitySource::List
    );
    assert_eq!(sonnet.capabilities.structured_output.value, Some(true));
    assert_eq!(
        sonnet.capabilities.structured_output.source,
        CapabilitySource::List
    );
}

#[test]
fn gemini_discovery_uses_models_list_filters_embeddings_and_paginates() {
    let server = MockServer::start(|request, _index| {
        if request.path == "/v1beta/models" {
            MockResponse::json(
                200,
                json!({
                    "models": [
                        {
                            "name": "models/gemini-2.5-flash",
                            "displayName": "Gemini 2.5 Flash",
                            "inputTokenLimit": 222222,
                            "outputTokenLimit": 33333,
                            "supportedGenerationMethods": ["generateContent", "streamGenerateContent"]
                        },
                        {
                            "name": "models/text-embedding-004",
                            "supportedGenerationMethods": ["embedContent"]
                        }
                    ],
                    "nextPageToken": "page2"
                }),
            )
        } else if request.path.starts_with("/v1beta/models?pageToken=page2") {
            MockResponse::json(
                200,
                json!({
                    "models": [{
                        "name": "models/custom-gemini",
                        "inputTokenLimit": 1000,
                        "outputTokenLimit": 100,
                        "supportedGenerationMethods": ["generateContent"]
                    }]
                }),
            )
        } else {
            MockResponse::json(
                404,
                json!({"error": {"message": "unexpected path", "status": "NOT_FOUND"}}),
            )
        }
    });
    let request = DiscoverRequest {
        base_url: Some(server.base_url.clone()),
        api_key: Some(SecretString::new("gem-key")),
        protocol: Some(ProviderKind::GoogleGemini),
        ..DiscoverRequest::default()
    };
    let response = discover_models(&ProviderRegistry::mock(), request).unwrap();
    assert_eq!(response.protocol, ProviderKind::GoogleGemini);
    assert_eq!(
        response
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        vec!["gemini-2.5-flash", "custom-gemini"]
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/v1beta/models");
    assert_eq!(
        requests[0]
            .headers
            .get("x-goog-api-key")
            .map(String::as_str),
        Some("gem-key")
    );
    assert!(requests[1]
        .path
        .starts_with("/v1beta/models?pageToken=page2"));

    let flash = find_model(&response, "gemini-2.5-flash");
    assert_eq!(flash.display_name.as_deref(), Some("Gemini 2.5 Flash"));
    assert_eq!(flash.capabilities.context_window.value, Some(222_222));
    assert_eq!(
        flash.capabilities.context_window.source,
        CapabilitySource::List
    );
    assert_eq!(flash.capabilities.max_output_tokens.value, Some(33_333));
    assert_eq!(
        flash.capabilities.max_output_tokens.source,
        CapabilitySource::List
    );
    assert_eq!(flash.capabilities.tool_calling.value, Some(true));
    assert_eq!(
        flash.capabilities.tool_calling.source,
        CapabilitySource::Catalog
    );
    assert_eq!(flash.capabilities.vision.value, Some(true));
    assert_eq!(flash.capabilities.vision.source, CapabilitySource::Catalog);
    assert_eq!(flash.capabilities.structured_output.value, Some(true));
    assert_eq!(
        flash.capabilities.structured_output.source,
        CapabilitySource::Catalog
    );

    let custom = find_model(&response, "custom-gemini");
    assert_eq!(custom.capabilities.context_window.value, Some(1000));
    assert_eq!(
        custom.capabilities.context_window.source,
        CapabilitySource::List
    );
    assert_eq!(custom.capabilities.max_output_tokens.value, Some(100));
    assert_eq!(custom.capabilities.tool_calling.value, None);
    assert_eq!(
        custom.capabilities.tool_calling.source,
        CapabilitySource::Unknown
    );
    assert_eq!(custom.capabilities.reasoning.supported.value, None);
    assert_eq!(
        custom.capabilities.reasoning.supported.source,
        CapabilitySource::Unknown
    );
}

#[test]
fn responses_discovery_explicit_and_auto_probe_use_models_endpoint() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            200,
            json!({
                "object": "list",
                "data": [{"id": "gpt-5", "owned_by": "openai"}],
                "has_more": false
            }),
        )
    });
    let explicit = discover_models(
        &ProviderRegistry::mock(),
        DiscoverRequest {
            base_url: Some(format!("{}/v1/responses", server.base_url)),
            api_key: Some(SecretString::new("sk-resp")),
            protocol: Some(ProviderKind::OpenAiResponses),
            ..DiscoverRequest::default()
        },
    )
    .unwrap();
    assert_eq!(explicit.protocol, ProviderKind::OpenAiResponses);
    assert_eq!(explicit.models[0].id, "gpt-5");
    assert_eq!(
        explicit.models[0].capabilities.context_window.value,
        Some(400_000)
    );
    let requests = server.requests();
    assert_eq!(requests[0].path, "/v1/models");
    assert_eq!(
        requests[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-resp")
    );

    let inferred = discover_models(
        &ProviderRegistry::mock(),
        DiscoverRequest {
            base_url: Some(format!("{}/v1/responses", server.base_url)),
            api_key: Some(SecretString::new("sk-resp")),
            ..DiscoverRequest::default()
        },
    )
    .unwrap();
    assert_eq!(inferred.protocol, ProviderKind::OpenAiResponses);
    assert_eq!(server.request_count(), 2);
}

#[test]
fn auto_probe_detects_anthropic_shape_at_shared_v1_models_endpoint() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            200,
            json!({
                "data": [{"type": "model", "id": "claude-x", "display_name": "Claude X"}],
                "has_more": false
            }),
        )
    });
    let response = discover_models(
        &ProviderRegistry::mock(),
        DiscoverRequest {
            base_url: Some(format!("{}/v1", server.base_url)),
            api_key: Some(SecretString::new("sk-ant")),
            ..DiscoverRequest::default()
        },
    )
    .unwrap();
    assert_eq!(response.protocol, ProviderKind::AnthropicMessages);
    assert_eq!(response.models[0].id, "claude-x");
    assert!(response
        .warnings
        .iter()
        .any(|warning| warning.contains("detected Anthropic")));
    assert_eq!(server.request_count(), 1);
}

#[test]
fn auto_probe_selects_openai_compatible_and_warns_about_shared_endpoint() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(200, json!({"object": "list", "data": [{"id": "gpt-5"}]}))
    });
    let response = discover_models(
        &ProviderRegistry::mock(),
        DiscoverRequest {
            base_url: Some(format!("{}/v1", server.base_url)),
            api_key: Some(SecretString::new("sk-test")),
            ..DiscoverRequest::default()
        },
    )
    .unwrap();
    assert_eq!(response.protocol, ProviderKind::OpenAiChatCompletions);
    assert!(response
        .warnings
        .iter()
        .any(|warning| warning.contains("protocol not specified")));
    assert_eq!(server.request_count(), 1);
}

#[test]
fn discovery_failures_are_clear_and_auto_probe_is_bounded() {
    let no_list_server =
        MockServer::start(|_request, _index| MockResponse::json(200, json!({"ok": true})));
    let error = discover_models(
        &ProviderRegistry::mock(),
        DiscoverRequest {
            base_url: Some(format!("{}/v1", no_list_server.base_url)),
            api_key: Some(SecretString::new("sk-secret")),
            protocol: Some(ProviderKind::OpenAiChatCompletions),
            ..DiscoverRequest::default()
        },
    )
    .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::DiscoveryFailed);
    assert!(error.message.contains("no data/models array"));
    assert!(!error.message.contains("sk-secret"));

    let not_found_server = MockServer::start(|_request, _index| {
        MockResponse::json(
            404,
            json!({"error": {"message": "not found", "type": "invalid_request_error"}}),
        )
    });
    let error = discover_models(
        &ProviderRegistry::mock(),
        DiscoverRequest {
            base_url: Some(not_found_server.base_url.clone()),
            api_key: Some(SecretString::new("sk-secret")),
            protocol: Some(ProviderKind::OpenAiChatCompletions),
            ..DiscoverRequest::default()
        },
    )
    .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::InvalidRequest);
    assert_eq!(error.status, Some(404));
    assert!(error
        .message
        .contains("model discovery failed for openai_chat_completions"));

    let error = discover_models(
        &ProviderRegistry::mock(),
        DiscoverRequest {
            base_url: Some(not_found_server.base_url.clone()),
            api_key: Some(SecretString::new("sk-secret")),
            ..DiscoverRequest::default()
        },
    )
    .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::DiscoveryFailed);
    assert!(error.message.contains("openai_chat_completions"));
    assert!(error.message.contains("anthropic_messages"));
    assert!(error.message.contains("google_gemini"));
    assert!(!error.message.contains("sk-secret"));
    assert_eq!(not_found_server.request_count(), 4);
}

#[test]
fn discovery_redacts_api_key_and_sensitive_headers_in_errors_and_responses() {
    let server = MockServer::start(|_request, index| {
        if index == 0 {
            MockResponse::json(
                401,
                json!({
                    "error": {
                        "message": "bad key sk-discovery-secret and header header-secret-value",
                        "type": "invalid_request_error"
                    }
                }),
            )
        } else {
            MockResponse::json(200, json!({"object": "list", "data": [{"id": "gpt-5"}]}))
        }
    });
    let mut headers = BTreeMap::new();
    headers.insert("x-api-token".into(), "header-secret-value".into());
    headers.insert("x-custom".into(), "visible".into());
    let request = DiscoverRequest {
        base_url: Some(format!("{}/v1", server.base_url)),
        api_key: Some(SecretString::new("sk-discovery-secret")),
        headers: headers.clone(),
        protocol: Some(ProviderKind::OpenAiChatCompletions),
        ..DiscoverRequest::default()
    };
    let debug = format!("{request:?}");
    assert!(!debug.contains("sk-discovery-secret"));
    assert!(!debug.contains("header-secret-value"));
    let error = discover_models(&ProviderRegistry::mock(), request).unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::Auth);
    assert!(!error.message.contains("sk-discovery-secret"));
    assert!(!error.message.contains("header-secret-value"));
    assert!(error.message.contains("<redacted>"));

    let response = discover_models(
        &ProviderRegistry::mock(),
        DiscoverRequest {
            base_url: Some(format!("{}/v1", server.base_url)),
            api_key: Some(SecretString::new("sk-success-secret")),
            headers,
            protocol: Some(ProviderKind::OpenAiChatCompletions),
            ..DiscoverRequest::default()
        },
    )
    .unwrap();
    let serialized = serde_json::to_string(&response).unwrap();
    assert!(!serialized.contains("sk-success-secret"));
    assert!(!serialized.contains("header-secret-value"));
    assert!(server.request_count() >= 2);
}

#[test]
fn route_without_model_can_discover_and_config_overrides_apply() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(200, json!({"object": "list", "data": [{"id": "gpt-5"}]}))
    });
    let config = format!(
        r#"{{
            "default": "route",
            "providers": {{
                "route": {{
                    "kind": "openai_chat_completions",
                    "base_url": "{}/v1",
                    "api_key": "sk-route-secret",
                    "headers": {{"x-route": "yes"}},
                    "model_capabilities": {{
                        "gpt-5": {{"context_window": 111111, "reasoning_efforts": ["low"]}}
                    }}
                }}
            }}
        }}"#,
        server.base_url
    );
    let registry = ProviderRegistry::from_json(config.as_bytes()).unwrap();
    let response = discover_models(
        &registry,
        DiscoverRequest {
            provider: Some("route".into()),
            capability_overrides: BTreeMap::from([(
                "gpt-5".to_string(),
                ModelCapabilityOverride {
                    context_window: Some(222_222),
                    ..ModelCapabilityOverride::default()
                },
            )]),
            ..DiscoverRequest::default()
        },
    )
    .unwrap();
    let requests = server.requests();
    assert_eq!(
        requests[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-route-secret")
    );
    assert_eq!(
        requests[0].headers.get("x-route").map(String::as_str),
        Some("yes")
    );
    let gpt5 = find_model(&response, "gpt-5");
    assert_eq!(gpt5.capabilities.context_window.value, Some(222_222));
    assert_eq!(
        gpt5.capabilities.context_window.source,
        CapabilitySource::Override
    );
    assert_eq!(
        gpt5.capabilities.reasoning.efforts.value,
        Some(vec!["low".to_string()])
    );
    assert_eq!(
        gpt5.capabilities.reasoning.efforts.source,
        CapabilitySource::Override
    );
    assert_eq!(gpt5.capabilities.max_output_tokens.value, Some(128_000));
    assert_eq!(
        gpt5.capabilities.max_output_tokens.source,
        CapabilitySource::Catalog
    );
}

#[test]
fn discovery_missing_env_key_fails_before_http() {
    let env_name = format!("AGENT_MODEL_DISCOVERY_MISSING_{}", std::process::id());
    std::env::remove_var(&env_name);
    let server = MockServer::start(|_request, _index| MockResponse::json(200, json!({"data": []})));
    let error = discover_models(
        &ProviderRegistry::mock(),
        DiscoverRequest {
            base_url: Some(server.base_url.clone()),
            api_key_env: Some(env_name.clone()),
            protocol: Some(ProviderKind::OpenAiChatCompletions),
            ..DiscoverRequest::default()
        },
    )
    .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::MissingCredential);
    assert!(error.message.contains(&env_name));
    assert_eq!(server.request_count(), 0);
}
