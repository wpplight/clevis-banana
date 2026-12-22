mod support;

use std::sync::Arc;

use agent_model::{
    build_provider, build_provider_with_store, CancelToken, ChatMessage, ChatRequest, EgressConfig,
    EgressCustomRule, EgressGateway, EgressMatchingConfig, MemoryEgressStore, ProviderConfig,
    ProviderErrorCode, ProviderKind, RetryPolicy, Role, SecretString, StreamEvent, ToolCall,
    ToolDefinition, EGRESS_STORAGE_PATH,
};
use serde_json::json;
use support::{MockResponse, MockServer};

const LITERAL_SECRET: &str = "TOP_SECRET_LITERAL";
const TOOL_SECRET: &str = "TOOL_ARG_SECRET_TERM";
const ALLOWED: &str = "ALLOW_PUBLIC";

fn egress_config() -> EgressConfig {
    EgressConfig {
        enabled: true,
        policy_version: "test-v1".into(),
        session_scope: "session-a".into(),
        salt: Some(SecretString::new("test-salt")),
        literal_terms: vec![LITERAL_SECRET.into(), TOOL_SECRET.into()],
        custom_rules: vec![EgressCustomRule {
            id: "ticket".into(),
            pattern: r"TICKET-[0-9]{4}".into(),
            kind: Some("ticket".into()),
            capture_group: None,
            case_sensitive: None,
            enabled: true,
        }],
        allowlist: vec![ALLOWED.into()],
        replacement_format: "[REDACTED:{kind}:{digest}]".into(),
        matching: EgressMatchingConfig::default(),
    }
}

#[derive(Clone, Copy)]
enum Proto {
    OpenAi,
    Responses,
    Anthropic,
    Gemini,
}

impl Proto {
    fn kind(self) -> ProviderKind {
        match self {
            Self::OpenAi => ProviderKind::OpenAiChatCompletions,
            Self::Responses => ProviderKind::OpenAiResponses,
            Self::Anthropic => ProviderKind::AnthropicMessages,
            Self::Gemini => ProviderKind::GoogleGemini,
        }
    }

    fn model(self) -> &'static str {
        match self {
            Self::OpenAi => "gpt-test",
            Self::Responses => "gpt-test",
            Self::Anthropic => "claude-test",
            Self::Gemini => "gemini-test",
        }
    }
}

fn response_for(proto: Proto, stream: bool) -> MockResponse {
    if stream {
        let sse = match proto {
            Proto::OpenAi => concat!(
                "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-test\",\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            )
            .to_string(),
            Proto::Responses => concat!(
                "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-test\"}}\n\n",
                "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"ok\"}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-test\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\",\"annotations\":[]}]}]}}\n\n"
            )
            .to_string(),
            Proto::Anthropic => concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-test\",\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
                "event: content_block_stop\n",
                "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: message_delta\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n"
            )
            .to_string(),
            Proto::Gemini => "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ok\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":1}}\n\n".to_string(),
        };
        MockResponse::sse(sse)
    } else {
        let body = match proto {
            Proto::OpenAi => json!({
                "id": "chatcmpl-1",
                "model": "gpt-test",
                "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
            }),
            Proto::Responses => json!({
                "id": "resp_1",
                "model": "gpt-test",
                "status": "completed",
                "output": [{"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": "ok", "annotations": []}]}]
            }),
            Proto::Anthropic => json!({
                "id": "msg_1",
                "model": "claude-test",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn"
            }),
            Proto::Gemini => json!({
                "candidates": [{"content": {"parts": [{"text": "ok"}], "role": "model"}, "finishReason": "STOP"}]
            }),
        };
        MockResponse::json(200, body)
    }
}

fn provider_config(proto: Proto, server: &MockServer, egress: EgressConfig) -> ProviderConfig {
    ProviderConfig {
        kind: proto.kind(),
        base_url: Some(match proto {
            Proto::OpenAi | Proto::Responses => format!("{}/v1", server.base_url),
            Proto::Anthropic | Proto::Gemini => server.base_url.clone(),
        }),
        api_key: Some(SecretString::new("sk-provider-secret-key")),
        model: Some(proto.model().into()),
        retry: RetryPolicy {
            max_retries: 0,
            initial_backoff_ms: 1,
            max_backoff_ms: 5,
        },
        egress,
        ..ProviderConfig::default()
    }
}

fn sensitive_request() -> ChatRequest {
    ChatRequest {
        messages: vec![
            ChatMessage::system(format!("system {LITERAL_SECRET}")),
            ChatMessage::user(format!(
                "literal {LITERAL_SECRET} password=hunter2 Bearer abcdefghijk allow {ALLOWED} ticket TICKET-1234"
            )),
            ChatMessage {
                role: Role::Assistant,
                content: Some("calling".into()),
                tool_calls: vec![ToolCall {
                    id: "call_1".into(),
                    name: "click".into(),
                    arguments: json!({"password": TOOL_SECRET}),
                    arguments_json: None,
                }],
                ..ChatMessage::assistant("")
            },
            ChatMessage::tool("call_1", Some("click".into()), "password=tool-result-secret"),
        ],
        tools: vec![ToolDefinition {
            name: "click".into(),
            description: format!("description {LITERAL_SECRET}"),
            parameters: json!({"type": "object", "description": LITERAL_SECRET}),
            strict: None,
        }],
        extra_body: Some(json!({"metadata": {"note": "password=extra-secret"}})),
        ..ChatRequest::default()
    }
}

fn assert_redacted(body: &str) {
    for raw in [
        LITERAL_SECRET,
        TOOL_SECRET,
        "hunter2",
        "abcdefghijk",
        "tool-result-secret",
        "extra-secret",
        "TICKET-1234",
    ] {
        assert!(!body.contains(raw), "raw value leaked: {raw}; body={body}");
    }
    assert!(body.contains(ALLOWED));
    assert!(body.contains("[REDACTED:literal:"));
    assert!(body.contains("[REDACTED:password:"));
    assert!(body.contains("[REDACTED:bearer_token:"));
    assert!(body.contains("[REDACTED:ticket:"));
}

#[test]
fn all_four_protocols_redact_non_stream_and_stream_request_bodies() {
    for proto in [
        Proto::OpenAi,
        Proto::Responses,
        Proto::Anthropic,
        Proto::Gemini,
    ] {
        let server = MockServer::start(move |request, _index| {
            let path_stream = request.path.contains("streamGenerateContent");
            let stream = request
                .json()
                .get("stream")
                .and_then(|value| value.as_bool())
                .unwrap_or(path_stream);
            response_for(proto, stream)
        });
        let store = Arc::new(MemoryEgressStore::new());
        let config = provider_config(proto, &server, egress_config());
        let provider = build_provider_with_store(&config, Some(store)).unwrap();
        let request = sensitive_request();
        let cancel = CancelToken::new();

        for _ in 0..2 {
            let response = provider.complete(&request, &cancel).unwrap();
            assert_eq!(response.content, "ok");
        }
        for _ in 0..2 {
            let mut events: Vec<StreamEvent> = Vec::new();
            let response = provider
                .stream(&request, &cancel, &mut |event| {
                    events.push(event);
                    Ok(())
                })
                .unwrap();
            assert_eq!(response.content, "ok");
            assert!(events
                .iter()
                .any(|event| matches!(event, StreamEvent::Finish { .. })));
        }

        let requests = server.requests();
        assert_eq!(requests.len(), 4);
        for request in &requests {
            assert_eq!(request.method, "POST");
            assert_redacted(&request.body);
        }
        assert_eq!(requests[0].body, requests[1].body);
        assert_eq!(requests[2].body, requests[3].body);
    }
}

#[test]
fn retry_reuses_identical_redacted_request_bytes() {
    let server = MockServer::start(|_request, index| {
        if index == 0 {
            MockResponse::json(
                500,
                json!({"error": {"message": "transient", "type": "server_error"}}),
            )
        } else {
            response_for(Proto::OpenAi, false)
        }
    });
    let mut config = provider_config(Proto::OpenAi, &server, egress_config());
    config.retry = RetryPolicy {
        max_retries: 1,
        initial_backoff_ms: 1,
        max_backoff_ms: 5,
    };
    let store = Arc::new(MemoryEgressStore::new());
    let provider = build_provider_with_store(&config, Some(store)).unwrap();
    provider
        .complete(&sensitive_request(), &CancelToken::new())
        .unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body, requests[1].body);
    assert_redacted(&requests[0].body);

    let stream_server = MockServer::start(|_request, index| {
        if index == 0 {
            MockResponse::json(
                500,
                json!({"error": {"message": "transient", "type": "server_error"}}),
            )
        } else {
            response_for(Proto::OpenAi, true)
        }
    });
    let mut stream_config = provider_config(Proto::OpenAi, &stream_server, egress_config());
    stream_config.retry = RetryPolicy {
        max_retries: 1,
        initial_backoff_ms: 1,
        max_backoff_ms: 5,
    };
    let stream_provider =
        build_provider_with_store(&stream_config, Some(Arc::new(MemoryEgressStore::new())))
            .unwrap();
    let mut events = Vec::new();
    stream_provider
        .stream(&sensitive_request(), &CancelToken::new(), &mut |event| {
            events.push(event);
            Ok(())
        })
        .unwrap();
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::Finish { .. })));
    let stream_requests = stream_server.requests();
    assert_eq!(stream_requests.len(), 2);
    assert_eq!(stream_requests[0].body, stream_requests[1].body);
    assert_redacted(&stream_requests[0].body);
}

#[test]
fn append_turn_preserves_old_message_prefix_hash() {
    let server = MockServer::start(|_request, _index| response_for(Proto::OpenAi, false));
    let store = Arc::new(MemoryEgressStore::new());
    let config = provider_config(Proto::OpenAi, &server, egress_config());
    let provider = build_provider_with_store(&config, Some(store)).unwrap();
    let first = ChatMessage::user(format!(
        "first {LITERAL_SECRET} password=old-secret Bearer abcdefghijk allow {ALLOWED} ticket TICKET-1234"
    ));
    let second = ChatMessage::user("second turn");

    provider
        .complete(
            &ChatRequest {
                messages: vec![first.clone()],
                ..ChatRequest::default()
            },
            &CancelToken::new(),
        )
        .unwrap();
    provider
        .complete(
            &ChatRequest {
                messages: vec![first, second],
                ..ChatRequest::default()
            },
            &CancelToken::new(),
        )
        .unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let old_body = &requests[0].body;
    let new_body = &requests[1].body;
    assert_redacted(old_body);
    assert_redacted(new_body);
    assert_ne!(old_body, new_body);

    let old_value: serde_json::Value = serde_json::from_str(old_body).unwrap();
    let new_value: serde_json::Value = serde_json::from_str(new_body).unwrap();
    let old_message = serde_json::to_vec(&old_value["messages"][0]).unwrap();
    let new_message = serde_json::to_vec(&new_value["messages"][0]).unwrap();
    assert_eq!(old_message, new_message);
    let old_message_text = String::from_utf8(old_message.clone()).unwrap();
    let old_prefix_end = old_body.find(&old_message_text).unwrap() + old_message.len();
    let new_prefix_end = new_body.find(&old_message_text).unwrap() + old_message.len();
    assert_eq!(
        agent_model::sha256_hex(&old_body.as_bytes()[..old_prefix_end]),
        agent_model::sha256_hex(&new_body.as_bytes()[..new_prefix_end])
    );
}

#[test]
fn idempotence_placeholder_protection_and_collision_avoidance() {
    let store = Arc::new(MemoryEgressStore::new());
    let config = egress_config();
    let gateway = EgressGateway::new(&config, Some(store.clone())).unwrap();
    let body = br#"{"messages":[{"role":"user","content":"password=hunter2 [REDACTED:api_key:deadbeefdeadbeef]"}]}"#;
    let (first, diagnostics) = gateway.apply_to_body(body).unwrap();
    assert_eq!(diagnostics.redacted_count, 1);
    let (second, diagnostics) = gateway.apply_to_body(&first).unwrap();
    assert_eq!(first, second);
    assert_eq!(diagnostics.redacted_count, 0);
    let text = String::from_utf8(first).unwrap();
    assert!(text.contains("[REDACTED:api_key:deadbeefdeadbeef]"));
    assert!(!text.contains("hunter2"));
    assert!(!text.contains("REDACTED:password:deadbeefdeadbeef"));

    let snapshot = store.snapshot();
    for (key, value) in &snapshot {
        assert!(key.starts_with(agent_model::EGRESS_STORAGE_KEY_PREFIX));
        let payload = String::from_utf8_lossy(value);
        assert!(!payload.contains("hunter2"));
    }
    let summaries = serde_json::to_string(&agent_model::ProviderRegistry::from_json_with_store(
        br#"{"kind":"openai_chat_completions","api_key":"sk-summary-secret","model":"gpt-test","egress":{"enabled":true,"session_scope":"s","salt":"salt-value","literal_terms":["TERM_SECRET"],"allowlist":["ALLOW_SECRET"]}}"#,
        Some(store),
    )
    .unwrap()
    .summaries())
    .unwrap();
    assert!(!summaries.contains("sk-summary-secret"));
    assert!(!summaries.contains("salt-value"));
    assert!(!summaries.contains("TERM_SECRET"));
    assert!(!summaries.contains("ALLOW_SECRET"));
}

#[test]
fn policy_change_is_explicit_and_old_mapping_is_retained() {
    let store = Arc::new(MemoryEgressStore::new());
    let base = egress_config();
    let gateway_a = EgressGateway::new(&base, Some(store.clone())).unwrap();
    let (body_a, diag_a) = gateway_a
        .apply_to_body(br#"{"messages":[{"role":"user","content":"password=hunter2"}]}"#)
        .unwrap();
    let fp_a = diag_a.policy.policy_fingerprint.clone().unwrap();

    let mut changed = base.clone();
    changed.literal_terms.push("NEW_TERM".into());
    let gateway_b = EgressGateway::new(&changed, Some(store.clone())).unwrap();
    let (body_b, diag_b) = gateway_b
        .apply_to_body(br#"{"messages":[{"role":"user","content":"password=hunter2"}]}"#)
        .unwrap();
    let fp_b = diag_b.policy.policy_fingerprint.clone().unwrap();
    assert_ne!(fp_a, fp_b);
    assert_ne!(body_a, body_b);
    assert!(diag_b.policy.policy_version == "test-v1");

    let gateway_reverted = EgressGateway::new(&base, Some(store.clone())).unwrap();
    let (body_again, _) = gateway_reverted
        .apply_to_body(br#"{"messages":[{"role":"user","content":"password=hunter2"}]}"#)
        .unwrap();
    assert_eq!(body_a, body_again);
    let snapshot = store.snapshot();
    assert!(snapshot.keys().any(|key| key.contains(&fp_a)));
    assert!(snapshot.keys().any(|key| key.contains(&fp_b)));
}

#[test]
fn reload_restart_and_cross_process_placeholder_are_stable() {
    let store = Arc::new(MemoryEgressStore::new());
    let config = egress_config();
    let body = br#"{"messages":[{"role":"user","content":"password=hunter2"}]}"#;
    let gateway_a = EgressGateway::new(&config, Some(store.clone())).unwrap();
    let (body_a, _) = gateway_a.apply_to_body(body).unwrap();
    drop(gateway_a);

    let gateway_b = EgressGateway::new(&config, Some(store.clone())).unwrap();
    let (body_b, _) = gateway_b.apply_to_body(body).unwrap();
    assert_eq!(body_a, body_b);

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("cross_process_child_helper")
        .arg("--nocapture")
        .env("AGENT_MODEL_EGRESS_CHILD", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "child failed: {:?}", output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find(|line| line.starts_with("EGRESS_CHILD_PLACEHOLDER="))
        .expect("child placeholder line");
    let child_placeholder = line.trim_start_matches("EGRESS_CHILD_PLACEHOLDER=");
    let text = String::from_utf8(body_a.clone()).unwrap();
    assert!(
        text.contains(child_placeholder),
        "parent={text}, child={child_placeholder}"
    );
}

#[test]
fn cross_process_child_helper() {
    if std::env::var("AGENT_MODEL_EGRESS_CHILD").ok().as_deref() != Some("1") {
        return;
    }
    let store = Arc::new(MemoryEgressStore::new());
    let gateway = EgressGateway::new(&egress_config(), Some(store)).unwrap();
    let (placeholder, _) = gateway.redact_text("password=hunter2").unwrap();
    println!("EGRESS_CHILD_PLACEHOLDER={placeholder}");
}

#[test]
fn enabled_without_storage_fails_and_disabled_preserves_existing_behavior() {
    let server = MockServer::start(|_request, _index| response_for(Proto::OpenAi, false));
    let mut enabled = provider_config(Proto::OpenAi, &server, egress_config());
    enabled.egress.enabled = true;
    let error = match build_provider_with_store(&enabled, None) {
        Ok(_) => panic!("enabled egress without storage must fail"),
        Err(error) => error,
    };
    assert_eq!(error.code, ProviderErrorCode::EgressFailed);
    assert!(error.message.contains("storage"));

    let mut disabled = enabled;
    disabled.egress.enabled = false;
    let provider = build_provider(&disabled).unwrap();
    assert!(provider.egress_info().is_none());
    provider
        .complete(&sensitive_request(), &CancelToken::new())
        .unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].body.contains(LITERAL_SECRET));
    assert!(requests[0].body.contains("hunter2"));
}

#[test]
fn concurrent_gateways_sharing_store_create_one_mapping() {
    let store = Arc::new(MemoryEgressStore::new());
    let config = egress_config();
    let mut handles = Vec::new();
    for _ in 0..8 {
        let store = Arc::clone(&store);
        let config = config.clone();
        handles.push(std::thread::spawn(move || {
            let gateway = EgressGateway::new(&config, Some(store)).unwrap();
            gateway
                .redact_text("password=concurrent-first-hash-secret")
                .unwrap()
                .0
        }));
    }
    let outputs = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect::<Vec<_>>();
    assert!(outputs.iter().all(|output| output == &outputs[0]));
    let snapshot = store.snapshot();
    assert_eq!(
        snapshot.keys().filter(|key| key.contains("/map/")).count(),
        1
    );
    for value in snapshot.values() {
        let payload = String::from_utf8_lossy(value);
        assert!(!payload.contains("concurrent-first-hash-secret"));
    }
}

#[test]
fn provider_config_json_supports_external_egress_fields_and_redacts_debug() {
    let config: ProviderConfig = serde_json::from_value(json!({
        "kind": "openai_chat_completions",
        "api_key": "sk-config-secret",
        "model": "gpt-test",
        "egress": {
            "enabled": true,
            "policy_version": "custom-v2",
            "session_scope": "conversation-42",
            "salt": "config-salt-secret",
            "literal_terms": ["EXTERNAL_TERM_SECRET"],
            "custom_rules": [{
                "id": "employee",
                "pattern": "EMP-[0-9]{6}",
                "kind": "employee_id",
                "capture_group": 0,
                "case_sensitive": true,
                "enabled": true
            }],
            "allowlist": ["ALLOWED_PUBLIC"],
            "replacement_format": "<{policy_version}:{kind}:{digest}>",
            "matching": {"case_sensitive": false, "normalization": "none"}
        }
    }))
    .unwrap();
    assert!(config.egress.enabled);
    assert_eq!(config.egress.policy_version, "custom-v2");
    assert_eq!(config.egress.literal_terms, vec!["EXTERNAL_TERM_SECRET"]);
    assert_eq!(config.egress.custom_rules[0].id, "employee");
    assert_eq!(config.egress.allowlist, vec!["ALLOWED_PUBLIC"]);
    assert_eq!(
        config.egress.replacement_format,
        "<{policy_version}:{kind}:{digest}>"
    );
    assert!(!config.egress.matching.case_sensitive);
    let debug = format!("{config:?}");
    for secret in [
        "sk-config-secret",
        "config-salt-secret",
        "EXTERNAL_TERM_SECRET",
        "ALLOWED_PUBLIC",
        "EMP-[0-9]{6}",
    ] {
        assert!(!debug.contains(secret), "debug leaked {secret}: {debug}");
    }
    assert_eq!(EGRESS_STORAGE_PATH, "/agent/model");
}
