mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use agent_contracts::{
    ContextEntry, ContextRole, ModelRequest, Rect, ToolRisk, ToolSchema, UiElement,
};
use agent_model::{
    build_provider, CancelToken, ChatMessage, ChatProvider, ChatRequest, ChatResponse,
    FinishReason, OpenAiMaxTokensField, ProviderConfig, ProviderErrorCode, ProviderKind,
    ProviderLlmAdapter, ReasoningOptions, ResponseFormat, RetryPolicy, SecretString, StreamEvent,
    ToolCall, ToolChoice, ToolDefinition,
};
use serde_json::json;
use support::{MockResponse, MockServer};

fn openai_config(
    server: &MockServer,
    api_key: Option<&str>,
    env_name: Option<&str>,
) -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::OpenAiChatCompletions,
        base_url: Some(format!("{}/v1", server.base_url)),
        api_key_env: env_name.map(str::to_string),
        api_key: api_key.map(SecretString::new),
        model: Some("gpt-test".into()),
        retry: RetryPolicy {
            max_retries: 0,
            initial_backoff_ms: 1,
            max_backoff_ms: 5,
        },
        ..ProviderConfig::default()
    }
}

fn anthropic_config(
    server: &MockServer,
    api_key: Option<&str>,
    env_name: Option<&str>,
) -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::AnthropicMessages,
        base_url: Some(server.base_url.clone()),
        api_key_env: env_name.map(str::to_string),
        api_key: api_key.map(SecretString::new),
        model: Some("claude-test".into()),
        retry: RetryPolicy {
            max_retries: 0,
            initial_backoff_ms: 1,
            max_backoff_ms: 5,
        },
        ..ProviderConfig::default()
    }
}

fn gemini_config(
    server: &MockServer,
    api_key: Option<&str>,
    env_name: Option<&str>,
) -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::GoogleGemini,
        base_url: Some(server.base_url.clone()),
        api_key_env: env_name.map(str::to_string),
        api_key: api_key.map(SecretString::new),
        model: Some("gemini-test".into()),
        retry: RetryPolicy {
            max_retries: 0,
            initial_backoff_ms: 1,
            max_backoff_ms: 5,
        },
        ..ProviderConfig::default()
    }
}

fn collect_stream(
    provider: &dyn ChatProvider,
    request: &ChatRequest,
    cancel: &CancelToken,
) -> (ChatResponse, Vec<StreamEvent>) {
    let mut events = Vec::new();
    let response = provider
        .stream(request, cancel, &mut |event| {
            events.push(event);
            Ok(())
        })
        .unwrap();
    (response, events)
}

#[test]
fn openai_complete_maps_request_and_response_over_http() {
    let env_name = format!("AGENT_MODEL_TEST_OPENAI_KEY_{}", std::process::id());
    std::env::set_var(&env_name, "sk-env-test");
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            200,
            json!({
                "id": "chatcmpl-1",
                "model": "gpt-test",
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "hello",
                        "reasoning_content": "because",
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "click", "arguments": "{\"target\":\"banana.button\"}"}
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": {
                    "prompt_tokens": 100,
                    "completion_tokens": 20,
                    "total_tokens": 120,
                    "prompt_tokens_details": {"cached_tokens": 30},
                    "completion_tokens_details": {"reasoning_tokens": 5}
                }
            }),
        )
    });
    let mut config = openai_config(&server, None, Some(&env_name));
    config.compat.openai_max_tokens_field = Some(OpenAiMaxTokensField::MaxCompletionTokens);
    config.compat.openai_reasoning_field = Some("reasoning_content".into());
    config.headers = BTreeMap::from([("x-config".into(), "cfg".into())]);
    config.extra_body = Some(json!({"nested": {"a": 1}}));
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("hello"),
            ChatMessage {
                role: agent_model::Role::Assistant,
                content: Some("calling".into()),
                reasoning: Some("thinking".into()),
                tool_calls: vec![ToolCall {
                    id: "call_0".into(),
                    name: "click".into(),
                    arguments: json!({"target": "banana.button"}),
                    arguments_json: None,
                }],
                ..ChatMessage::assistant("")
            },
            ChatMessage::tool("call_0", None, "ok"),
        ],
        tools: vec![ToolDefinition {
            name: "click".into(),
            description: "Click".into(),
            parameters: json!({"type": "object"}),
            strict: None,
        }],
        tool_choice: Some(ToolChoice::Tool("click".into())),
        response_format: Some(ResponseFormat::JsonSchema {
            name: "plan".into(),
            schema: json!({"type": "object"}),
            strict: Some(true),
            description: None,
        }),
        temperature: Some(0.2),
        top_p: Some(0.9),
        max_tokens: Some(256),
        stop: vec!["END".into()],
        reasoning: Some(ReasoningOptions {
            effort: Some("high".into()),
            ..ReasoningOptions::default()
        }),
        headers: BTreeMap::from([("x-request".into(), "req".into())]),
        extra_body: Some(json!({"nested": {"b": 2}})),
        ..ChatRequest::default()
    };
    let response = provider.complete(&request, &CancelToken::new()).unwrap();
    std::env::remove_var(&env_name);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/v1/chat/completions");
    assert_eq!(
        requests[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-env-test")
    );
    assert_eq!(
        requests[0].headers.get("x-config").map(String::as_str),
        Some("cfg")
    );
    assert_eq!(
        requests[0].headers.get("x-request").map(String::as_str),
        Some("req")
    );
    let body = requests[0].json();
    assert_eq!(body["model"], "gpt-test");
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["content"], "hello");
    assert_eq!(body["messages"][2]["reasoning_content"], "thinking");
    assert_eq!(
        body["messages"][2]["tool_calls"][0]["function"]["name"],
        "click"
    );
    assert_eq!(body["messages"][3]["tool_call_id"], "call_0");
    assert_eq!(body["tools"][0]["function"]["name"], "click");
    assert_eq!(body["tool_choice"]["function"]["name"], "click");
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(body["response_format"]["json_schema"]["name"], "plan");
    assert_eq!(body["temperature"], 0.2);
    assert_eq!(body["top_p"], 0.9);
    assert_eq!(body["max_completion_tokens"], 256);
    assert_eq!(body["stop"][0], "END");
    assert_eq!(body["reasoning_effort"], "high");
    assert_eq!(body["nested"]["a"], 1);
    assert_eq!(body["nested"]["b"], 2);

    assert_eq!(response.content, "hello");
    assert_eq!(response.reasoning.as_deref(), Some("because"));
    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].name, "click");
    assert_eq!(response.tool_calls[0].arguments["target"], "banana.button");
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(response.usage.input_tokens, 70);
    assert_eq!(response.usage.cache_read_tokens, 30);
    assert_eq!(response.usage.reasoning_tokens, 5);
    assert_eq!(response.usage.total_tokens, Some(120));
}

#[test]
fn openai_stream_parses_sse_over_http() {
    let frames = vec![
        format!(
            "data: {}\n\n",
            json!({"id":"chatcmpl-2","model":"gpt-test","choices":[{"delta":{"content":"hel"},"finish_reason":null}]})
        ),
        format!(
            "data: {}\n\n",
            json!({"choices":[{"delta":{"reasoning_content":"think"}}]})
        ),
        format!(
            "data: {}\n\n",
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"click","arguments":"{\"target\":"}}]}}]})
        ),
        format!(
            "data: {}\n\n",
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"banana.button\"}"}}]}}]})
        ),
        format!(
            "data: {}\n\n",
            json!({"choices":[{"delta":{"content":"lo"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":3}})
        ),
        "data: [DONE]\n\n".to_string(),
    ];
    let server = MockServer::start(move |_request, _index| {
        MockResponse::sse(String::new())
            .with_chunks(frames.clone())
            .with_chunk_delay(Duration::from_millis(1))
    });
    let config = openai_config(&server, Some("sk-test"), None);
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let (response, events) = collect_stream(provider.as_ref(), &request, &CancelToken::new());
    let requests = server.requests();
    assert_eq!(requests[0].path, "/v1/chat/completions");
    let body = requests[0].json();
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(response.content, "hello");
    assert_eq!(response.reasoning.as_deref(), Some("think"));
    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].arguments["target"], "banana.button");
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(response.usage.input_tokens, 5);
    assert_eq!(response.usage.output_tokens, 3);
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "hel")));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "lo")));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::ReasoningDelta { text, .. } if text == "think")));
    assert!(events.iter().any(|event| matches!(event, StreamEvent::ToolCallDelta { arguments_delta, .. } if arguments_delta.contains("target"))));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::Usage { .. })));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::Finish { .. })));
}

#[test]
fn anthropic_complete_maps_request_and_response_over_http() {
    let env_name = format!("AGENT_MODEL_TEST_ANTHROPIC_KEY_{}", std::process::id());
    std::env::set_var(&env_name, "sk-ant-env");
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            200,
            json!({
                "id": "msg_1",
                "model": "claude-test",
                "content": [
                    {"type": "thinking", "thinking": "hmm", "signature": "sig"},
                    {"type": "text", "text": "hello"},
                    {"type": "tool_use", "id": "toolu_1", "name": "click", "input": {"target": "banana.button"}}
                ],
                "stop_reason": "tool_use",
                "usage": {
                    "input_tokens": 50,
                    "output_tokens": 10,
                    "cache_read_input_tokens": 5,
                    "cache_creation_input_tokens": 2
                }
            }),
        )
    });
    let mut config = anthropic_config(&server, None, Some(&env_name));
    config.compat.anthropic_beta = vec!["beta-a".into(), "beta-b".into()];
    config.headers = BTreeMap::from([("x-config".into(), "cfg".into())]);
    config.extra_body = Some(json!({"metadata": {"user_id": "u1"}}));
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("hello"),
            ChatMessage {
                role: agent_model::Role::Assistant,
                content: Some("calling".into()),
                reasoning: Some("thinking".into()),
                reasoning_signature: Some("sig-1".into()),
                tool_calls: vec![ToolCall {
                    id: "toolu_0".into(),
                    name: "click".into(),
                    arguments: json!({"target": "banana.button"}),
                    arguments_json: None,
                }],
                ..ChatMessage::assistant("")
            },
            ChatMessage::tool("toolu_0", None, "ok"),
        ],
        tools: vec![ToolDefinition {
            name: "click".into(),
            description: "Click".into(),
            parameters: json!({"type": "object"}),
            strict: None,
        }],
        tool_choice: Some(ToolChoice::Tool("click".into())),
        response_format: Some(ResponseFormat::JsonSchema {
            name: "plan".into(),
            schema: json!({"type": "object"}),
            strict: None,
            description: None,
        }),
        temperature: Some(0.3),
        top_p: Some(0.8),
        top_k: Some(20),
        max_tokens: Some(512),
        stop: vec!["STOP".into()],
        reasoning: Some(ReasoningOptions {
            enabled: Some(true),
            effort: Some("high".into()),
            budget_tokens: Some(2048),
            include_thoughts: None,
        }),
        headers: BTreeMap::from([("x-request".into(), "req".into())]),
        extra_body: Some(json!({"top_level": true})),
        ..ChatRequest::default()
    };
    let response = provider.complete(&request, &CancelToken::new()).unwrap();
    std::env::remove_var(&env_name);

    let requests = server.requests();
    assert_eq!(requests[0].path, "/v1/messages");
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
    assert_eq!(
        requests[0]
            .headers
            .get("anthropic-beta")
            .map(String::as_str),
        Some("beta-a,beta-b")
    );
    assert_eq!(
        requests[0].headers.get("x-config").map(String::as_str),
        Some("cfg")
    );
    let body = requests[0].json();
    assert_eq!(body["model"], "claude-test");
    assert_eq!(body["max_tokens"], 512);
    assert!(body["system"].as_str().unwrap().contains("system prompt"));
    assert!(body["system"].as_str().unwrap().contains("JSON Schema"));
    assert_eq!(body["messages"][1]["content"][1]["type"], "thinking");
    assert_eq!(body["messages"][1]["content"][1]["signature"], "sig-1");
    assert_eq!(body["messages"][1]["content"][2]["type"], "tool_use");
    assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
    assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    assert_eq!(body["tool_choice"]["type"], "tool");
    assert!(body.get("temperature").is_none());
    assert_eq!(body["top_p"], 0.8);
    assert_eq!(body["top_k"], 20);
    assert_eq!(body["stop_sequences"][0], "STOP");
    assert_eq!(body["thinking"]["budget_tokens"], 2048);
    assert_eq!(body["output_config"]["effort"], "high");
    assert_eq!(body["metadata"]["user_id"], "u1");
    assert_eq!(body["top_level"], true);

    assert_eq!(response.content, "hello");
    assert_eq!(response.reasoning.as_deref(), Some("hmm"));
    assert_eq!(response.tool_calls[0].name, "click");
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(response.usage.input_tokens, 50);
    assert_eq!(response.usage.cache_read_tokens, 5);
    assert_eq!(response.usage.cache_write_tokens, 2);
    assert_eq!(response.usage.total_tokens, Some(67));
}

#[test]
fn anthropic_stream_parses_sse_over_http() {
    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-test\",\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let server = MockServer::start(move |_request, _index| MockResponse::sse(sse));
    let config = anthropic_config(&server, Some("sk-ant-test"), None);
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let (response, events) = collect_stream(provider.as_ref(), &request, &CancelToken::new());
    let requests = server.requests();
    assert_eq!(requests[0].path, "/v1/messages");
    assert_eq!(requests[0].json()["stream"], true);
    assert_eq!(response.content, "hi");
    assert_eq!(response.finish_reason, FinishReason::Stop);
    assert_eq!(response.usage.input_tokens, 3);
    assert_eq!(response.usage.output_tokens, 2);
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "hi")));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::Finish { .. })));
}

#[test]
fn gemini_complete_maps_request_and_response_over_http() {
    let env_name = format!("AGENT_MODEL_TEST_GEMINI_KEY_{}", std::process::id());
    std::env::set_var(&env_name, "gem-env-key");
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            200,
            json!({
                "responseId": "resp_1",
                "modelVersion": "gemini-test",
                "candidates": [{
                    "content": {"role": "model", "parts": [
                        {"text": "thinking", "thought": true},
                        {"text": "hello"},
                        {"functionCall": {"name": "click", "args": {"target": "banana.button"}}}
                    ]},
                    "finishReason": "STOP"
                }],
                "usageMetadata": {
                    "promptTokenCount": 100,
                    "candidatesTokenCount": 20,
                    "thoughtsTokenCount": 5,
                    "cachedContentTokenCount": 10,
                    "totalTokenCount": 135
                }
            }),
        )
    });
    let mut config = gemini_config(&server, None, Some(&env_name));
    config.compat.gemini_api_version = Some("v1beta".into());
    config.headers = BTreeMap::from([("x-config".into(), "cfg".into())]);
    config.extra_body = Some(json!({"safetySettings": [{"category": "HARM"}]}));
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("hello"),
            ChatMessage {
                role: agent_model::Role::Assistant,
                content: Some("calling".into()),
                tool_calls: vec![ToolCall {
                    id: "call_0".into(),
                    name: "click".into(),
                    arguments: json!({"target": "banana.button"}),
                    arguments_json: None,
                }],
                ..ChatMessage::assistant("")
            },
            ChatMessage::tool("call_0", None, "{\"ok\":true}"),
        ],
        tools: vec![ToolDefinition {
            name: "click".into(),
            description: "Click".into(),
            parameters: json!({"type": "object"}),
            strict: None,
        }],
        tool_choice: Some(ToolChoice::Tool("click".into())),
        response_format: Some(ResponseFormat::JsonSchema {
            name: "plan".into(),
            schema: json!({"type": "object"}),
            strict: None,
            description: None,
        }),
        temperature: Some(0.4),
        top_p: Some(0.7),
        top_k: Some(16),
        max_tokens: Some(1024),
        stop: vec!["END".into()],
        reasoning: Some(ReasoningOptions {
            effort: Some("medium".into()),
            budget_tokens: Some(2048),
            include_thoughts: Some(true),
            enabled: Some(true),
        }),
        headers: BTreeMap::from([("x-request".into(), "req".into())]),
        extra_body: Some(json!({"top_level": true})),
        ..ChatRequest::default()
    };
    let response = provider.complete(&request, &CancelToken::new()).unwrap();
    std::env::remove_var(&env_name);

    let requests = server.requests();
    assert_eq!(
        requests[0].path,
        "/v1beta/models/gemini-test:generateContent"
    );
    assert_eq!(
        requests[0]
            .headers
            .get("x-goog-api-key")
            .map(String::as_str),
        Some("gem-env-key")
    );
    assert_eq!(
        requests[0].headers.get("x-config").map(String::as_str),
        Some("cfg")
    );
    let body = requests[0].json();
    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"],
        "system prompt"
    );
    assert_eq!(body["contents"][1]["role"], "model");
    assert_eq!(
        body["contents"][1]["parts"][1]["functionCall"]["name"],
        "click"
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["response"]["ok"],
        true
    );
    assert_eq!(body["tools"][0]["functionDeclarations"][0]["name"], "click");
    assert_eq!(body["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
    assert_eq!(body["generationConfig"]["temperature"], 0.4);
    assert_eq!(body["generationConfig"]["topP"], 0.7);
    assert_eq!(body["generationConfig"]["topK"], 16);
    assert_eq!(body["generationConfig"]["maxOutputTokens"], 1024);
    assert_eq!(body["generationConfig"]["stopSequences"][0], "END");
    assert_eq!(
        body["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert_eq!(body["generationConfig"]["responseSchema"]["type"], "object");
    assert_eq!(
        body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "MEDIUM"
    );
    assert!(body["generationConfig"]["thinkingConfig"]
        .get("thinkingBudget")
        .is_none());
    assert_eq!(body["safetySettings"][0]["category"], "HARM");
    assert_eq!(body["top_level"], true);

    assert_eq!(response.content, "hello");
    assert_eq!(response.reasoning.as_deref(), Some("thinking"));
    assert_eq!(response.tool_calls[0].name, "click");
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(response.usage.input_tokens, 90);
    assert_eq!(response.usage.output_tokens, 25);
    assert_eq!(response.usage.reasoning_tokens, 5);
    assert_eq!(response.usage.total_tokens, Some(135));
}

#[test]
fn gemini_stream_parses_sse_over_http() {
    let frames = vec![
        format!(
            "data: {}\n\n",
            json!({"responseId":"resp_1","candidates":[{"content":{"parts":[{"text":"hel"}]}}]})
        ),
        format!(
            "data: {}\n\n",
            json!({"candidates":[{"content":{"parts":[{"text":"lo"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":1}})
        ),
    ];
    let server = MockServer::start(move |_request, _index| {
        MockResponse::sse(String::new())
            .with_chunks(frames.clone())
            .with_chunk_delay(Duration::from_millis(1))
    });
    let config = gemini_config(&server, Some("gem-key"), None);
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let (response, events) = collect_stream(provider.as_ref(), &request, &CancelToken::new());
    let requests = server.requests();
    assert_eq!(
        requests[0].path,
        "/v1beta/models/gemini-test:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        requests[0].json()["contents"][0]["parts"][0]["text"],
        "hello"
    );
    assert_eq!(response.content, "hello");
    assert_eq!(response.finish_reason, FinishReason::Stop);
    assert_eq!(response.usage.input_tokens, 2);
    assert_eq!(response.usage.output_tokens, 1);
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "hel")));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::Finish { .. })));
}

#[test]
fn retry_recovers_from_transient_http_error_and_respects_retry_after() {
    let server = MockServer::start(|_request, index| {
        if index == 0 {
            MockResponse::json(
                503,
                json!({"error": {"message": "overloaded", "type": "server_error"}}),
            )
            .with_header("retry-after-ms", "1")
        } else {
            MockResponse::json(
                200,
                json!({
                    "id": "chatcmpl-retry",
                    "model": "gpt-test",
                    "choices": [{"message": {"role": "assistant", "content": "recovered"}, "finish_reason": "stop"}]
                }),
            )
        }
    });
    let mut config = openai_config(&server, Some("sk-test"), None);
    config.retry = RetryPolicy {
        max_retries: 2,
        initial_backoff_ms: 1,
        max_backoff_ms: 5,
    };
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let response = provider.complete(&request, &CancelToken::new()).unwrap();
    assert_eq!(response.content, "recovered");
    assert_eq!(server.request_count(), 2);
}

#[test]
fn auth_error_is_not_retried_and_maps_metadata() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            401,
            json!({"error": {"message": "invalid api key", "type": "authentication_error"}}),
        )
        .with_header("x-request-id", "req-auth")
    });
    let mut config = openai_config(&server, Some("sk-bad"), None);
    config.retry = RetryPolicy {
        max_retries: 2,
        initial_backoff_ms: 1,
        max_backoff_ms: 5,
    };
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let error = provider
        .complete(&request, &CancelToken::new())
        .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::Auth);
    assert_eq!(error.status, Some(401));
    assert_eq!(error.request_id.as_deref(), Some("req-auth"));
    assert!(error.message.contains("invalid api key"));
    assert_eq!(server.request_count(), 1);
}

#[test]
fn context_overflow_maps_to_non_retryable_error() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            400,
            json!({"error": {"message": "This model's maximum context length is 8192 tokens", "type": "invalid_request_error"}}),
        )
    });
    let mut config = openai_config(&server, Some("sk-test"), None);
    config.retry = RetryPolicy {
        max_retries: 2,
        initial_backoff_ms: 1,
        max_backoff_ms: 5,
    };
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let error = provider
        .complete(&request, &CancelToken::new())
        .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::ContextWindowExceeded);
    assert_eq!(server.request_count(), 1);
}

#[test]
fn timeout_maps_to_timeout_error() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            200,
            json!({
                "choices": [{"message": {"content": "late"}, "finish_reason": "stop"}]
            }),
        )
        .with_before_response(Duration::from_millis(200))
    });
    let mut config = openai_config(&server, Some("sk-test"), None);
    config.timeout_ms = 30;
    config.connect_timeout_ms = 30;
    config.stream_idle_timeout_ms = 30;
    config.retry = RetryPolicy {
        max_retries: 0,
        initial_backoff_ms: 1,
        max_backoff_ms: 1,
    };
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let error = provider
        .complete(&request, &CancelToken::new())
        .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::Timeout);
    assert!(error.is_retryable());
}

#[test]
fn cancellation_stops_request_and_stream() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::sse("data: {\"choices\":[{\"delta\":{\"content\":\"one\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"two\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
    });
    let config = openai_config(&server, Some("sk-test"), None);
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let error = provider.complete(&request, &cancelled).unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::Cancelled);
    assert_eq!(server.request_count(), 0);

    let cancel = CancelToken::new();
    let mut seen = Vec::new();
    let error = provider
        .stream(&request, &cancel, &mut |event| {
            if let StreamEvent::TextDelta { text, .. } = &event {
                seen.push(text.clone());
                cancel.cancel();
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::Cancelled);
    assert_eq!(seen, vec!["one".to_string()]);
    assert_eq!(server.request_count(), 1);
}

#[test]
fn plan_adapter_uses_structured_output_and_handles_tool_calls() {
    let server = MockServer::start(|_request, index| {
        if index == 0 {
            MockResponse::json(
                200,
                json!({
                    "id": "chatcmpl-plan",
                    "model": "gpt-test",
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "```json\n{\"plan\":{\"actions\":[{\"kind\":\"click\",\"target\":\"banana.button\"}]},\"rationale\":\"planned\"}\n```"
                        },
                        "finish_reason": "stop"
                    }]
                }),
            )
        } else {
            MockResponse::json(
                200,
                json!({
                    "id": "chatcmpl-tool",
                    "model": "gpt-test",
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": "call_1",
                                "type": "function",
                                "function": {"name": "click", "arguments": "{\"target\":\"banana.button\"}"}
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                }),
            )
        }
    });
    let config = openai_config(&server, Some("sk-test"), None);
    let provider = build_provider(&config).unwrap();
    let adapter = ProviderLlmAdapter::new(Arc::clone(&provider), config);
    let request = ModelRequest {
        goal: "click banana.button".into(),
        history: vec![ContextEntry {
            session_id: "demo".into(),
            sequence: 1,
            role: ContextRole::User,
            content: "earlier".into(),
            preset: None,
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        }],
        elements: vec![UiElement {
            id: "banana.button".into(),
            label: "Banana".into(),
            kind: "button".into(),
            disabled: false,
            bounds: Some(Rect::new(0.0, 0.0, 10.0, 10.0)),
        }],
        tools: vec![ToolSchema {
            name: "click".into(),
            description: "Click an element".into(),
            input_schema: json!({"type": "object"}),
            risk: ToolRisk::Navigate,
        }],
        session_id: Some("demo".into()),
        preset: agent_contracts::AgentPreset::Banana,
    };
    let first = agent_model::LlmProvider::complete(&adapter, &request).unwrap();
    let second = agent_model::LlmProvider::complete(&adapter, &request).unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let body = requests[0].json();
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(
        body["response_format"]["json_schema"]["name"],
        "banana_plan"
    );
    assert_eq!(body["tools"][0]["function"]["name"], "click");
    assert!(body["messages"].as_array().unwrap().iter().any(|message| {
        message["content"]
            .as_str()
            .map(|content| content.contains("click banana.button"))
            .unwrap_or(false)
    }));
    assert_eq!(
        first.plan.actions,
        vec![agent_contracts::AgentAction::click("banana.button")]
    );
    assert_eq!(first.rationale.as_deref(), Some("planned"));
    assert_eq!(
        second.plan.actions,
        vec![agent_contracts::AgentAction::click("banana.button")]
    );
}

#[test]
fn missing_env_key_fails_before_http() {
    let env_name = format!("AGENT_MODEL_TEST_MISSING_KEY_{}", std::process::id());
    std::env::remove_var(&env_name);
    let server =
        MockServer::start(|_request, _index| MockResponse::json(200, json!({"choices": []})));
    let config = openai_config(&server, None, Some(&env_name));
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let error = provider
        .complete(&request, &CancelToken::new())
        .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::MissingCredential);
    assert!(error.message.contains(&env_name));
    assert_eq!(server.request_count(), 0);
}
