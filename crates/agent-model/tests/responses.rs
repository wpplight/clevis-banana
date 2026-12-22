mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use agent_model::{
    build_provider, CancelToken, ChatMessage, ChatRequest, FinishReason, ProviderConfig,
    ProviderErrorCode, ProviderKind, ReasoningOptions, ResponseFormat, RetryPolicy, SecretString,
    StreamEvent, ToolCall, ToolChoice, ToolDefinition,
};
use serde_json::json;
use support::{MockResponse, MockServer};

fn responses_config(server: &MockServer) -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::OpenAiResponses,
        base_url: Some(format!("{}/v1", server.base_url)),
        api_key: Some(SecretString::new("sk-test")),
        model: Some("gpt-test".into()),
        retry: RetryPolicy {
            max_retries: 0,
            initial_backoff_ms: 1,
            max_backoff_ms: 5,
        },
        ..ProviderConfig::default()
    }
}

#[test]
fn responses_complete_maps_request_and_response_over_http() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            200,
            json!({
                "id": "resp_1",
                "model": "gpt-test",
                "status": "completed",
                "output": [
                    {"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "because"}]},
                    {"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": "hello", "annotations": []}]},
                    {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "click", "arguments": "{\"target\":\"banana.button\"}"}
                ],
                "usage": {
                    "input_tokens": 100,
                    "output_tokens": 20,
                    "total_tokens": 120,
                    "input_tokens_details": {"cached_tokens": 30},
                    "output_tokens_details": {"reasoning_tokens": 5}
                }
            }),
        )
    });
    let mut config = responses_config(&server);
    config.compat.openai_responses_send_stop = Some(true);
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
                reasoning_signature: Some(
                    "{\"type\":\"reasoning\",\"id\":\"rs_0\",\"summary\":[]}".into(),
                ),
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
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/v1/responses");
    assert_eq!(
        requests[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-test")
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
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], false);
    assert_eq!(body["max_output_tokens"], 256);
    assert_eq!(body["temperature"], 0.2);
    assert_eq!(body["top_p"], 0.9);
    assert_eq!(body["stop"][0], "END");
    assert_eq!(body["input"][0]["role"], "system");
    assert_eq!(body["input"][1]["content"][0]["type"], "input_text");
    assert_eq!(body["input"][2]["type"], "reasoning");
    assert_eq!(body["input"][3]["type"], "message");
    assert_eq!(body["input"][3]["content"][0]["type"], "output_text");
    assert_eq!(body["input"][4]["type"], "function_call");
    assert_eq!(body["input"][4]["call_id"], "call_0");
    assert_eq!(body["input"][5]["type"], "function_call_output");
    assert_eq!(body["input"][5]["call_id"], "call_0");
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["name"], "click");
    assert_eq!(body["tools"][0]["strict"], false);
    assert_eq!(body["tool_choice"]["type"], "function");
    assert_eq!(body["tool_choice"]["name"], "click");
    assert_eq!(body["text"]["format"]["type"], "json_schema");
    assert_eq!(body["text"]["format"]["name"], "plan");
    assert_eq!(body["text"]["format"]["strict"], true);
    assert_eq!(body["reasoning"]["effort"], "high");
    assert_eq!(body["reasoning"]["summary"], "auto");
    assert_eq!(body["include"][0], "reasoning.encrypted_content");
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
fn responses_stream_parses_sse_over_http() {
    let frames = vec![
        format!(
            "data: {}\n\n",
            json!({"type":"response.created","response":{"id":"resp_2","model":"gpt-test"}})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":"rs_1","summary":[]}})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"think"})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"think"}]}})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.added","output_index":1,"item":{"type":"message","id":"msg_1","role":"assistant","content":[]}})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.output_text.delta","output_index":1,"delta":"hel"})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.output_text.delta","output_index":1,"delta":"lo"})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.done","output_index":1,"item":{"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"hello","annotations":[]}]}})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"click","arguments":""}})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.function_call_arguments.delta","output_index":2,"delta":"{\"target\":"})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.function_call_arguments.delta","output_index":2,"delta":"\"banana.button\"}"})
        ),
        format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.done","output_index":2,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"click","arguments":"{\"target\":\"banana.button\"}"}})
        ),
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_2",
                    "model": "gpt-test",
                    "status": "completed",
                    "output": [
                        {"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "think"}]},
                        {"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": "hello", "annotations": []}]},
                        {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "click", "arguments": "{\"target\":\"banana.button\"}"}
                    ],
                    "usage": {
                        "input_tokens": 100,
                        "output_tokens": 20,
                        "total_tokens": 120,
                        "input_tokens_details": {"cached_tokens": 30},
                        "output_tokens_details": {"reasoning_tokens": 5}
                    }
                }
            })
        ),
    ];
    let server = MockServer::start(move |_request, _index| {
        MockResponse::sse(String::new())
            .with_chunks(frames.clone())
            .with_chunk_delay(Duration::from_millis(1))
    });
    let config = responses_config(&server);
    let provider = build_provider(&config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let mut events = Vec::new();
    let response = provider
        .stream(&request, &CancelToken::new(), &mut |event| {
            events.push(event);
            Ok(())
        })
        .unwrap();
    let requests = server.requests();
    assert_eq!(requests[0].path, "/v1/responses");
    assert_eq!(requests[0].json()["stream"], true);
    assert_eq!(response.content, "hello");
    assert_eq!(response.reasoning.as_deref(), Some("think"));
    assert_eq!(response.tool_calls[0].name, "click");
    assert_eq!(response.tool_calls[0].arguments["target"], "banana.button");
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(response.usage.input_tokens, 70);
    assert_eq!(response.usage.cache_read_tokens, 30);
    assert_eq!(response.usage.reasoning_tokens, 5);
    assert_eq!(response.usage.total_tokens, Some(120));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::ReasoningDelta { text, .. } if text == "think")));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "hel")));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "lo")));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::ToolCallDelta { arguments_delta, .. } if arguments_delta.contains("target"))));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::Usage { .. })));
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::Finish { .. })));
}

#[test]
fn responses_retry_and_incomplete_status_over_http() {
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
                    "id": "resp_incomplete",
                    "model": "gpt-test",
                    "status": "incomplete",
                    "incomplete_details": {"reason": "max_output_tokens"},
                    "output": [
                        {"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": "partial", "annotations": []}]}
                    ]
                }),
            )
        }
    });
    let mut config = responses_config(&server);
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
    assert_eq!(response.content, "partial");
    assert_eq!(response.finish_reason, FinishReason::MaxTokens);
    assert_eq!(
        response.raw_finish_reason.as_deref(),
        Some("incomplete.max_output_tokens")
    );
    assert_eq!(server.request_count(), 2);
}

#[test]
fn responses_auth_error_redacts_secret_and_sensitive_headers() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::json(
            401,
            json!({
                "error": {
                    "message": "Incorrect API key provided: sk-responses-secret and header header-secret-value",
                    "type": "invalid_request_error"
                }
            }),
        )
        .with_header("x-request-id", "req-responses")
    });
    let mut config = responses_config(&server);
    config.api_key = Some(SecretString::new("sk-responses-secret"));
    config.headers = BTreeMap::from([("x-api-token".into(), "header-secret-value".into())]);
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
    assert_eq!(error.request_id.as_deref(), Some("req-responses"));
    assert!(!error.message.contains("sk-responses-secret"));
    assert!(!error.message.contains("header-secret-value"));
    assert!(error.message.contains("<redacted>"));
}

#[test]
fn responses_timeout_and_cancellation() {
    let timeout_server = MockServer::start(|_request, _index| {
        MockResponse::json(
            200,
            json!({
                "id": "resp_late",
                "status": "completed",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "late"}]}]
            }),
        )
        .with_before_response(Duration::from_millis(200))
    });
    let mut timeout_config = responses_config(&timeout_server);
    timeout_config.timeout_ms = 30;
    timeout_config.connect_timeout_ms = 30;
    timeout_config.stream_idle_timeout_ms = 30;
    timeout_config.retry = RetryPolicy {
        max_retries: 0,
        initial_backoff_ms: 1,
        max_backoff_ms: 1,
    };
    let timeout_provider = build_provider(&timeout_config).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let error = timeout_provider
        .complete(&request, &CancelToken::new())
        .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::Timeout);

    let cancelled = CancelToken::new();
    cancelled.cancel();
    let error = timeout_provider.complete(&request, &cancelled).unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::Cancelled);

    let stream_server = MockServer::start(|_request, _index| {
        MockResponse::sse(format!(
            "data: {}\n\n",
            json!({"type":"response.output_text.delta","output_index":0,"delta":"one"})
        ))
    });
    let stream_provider = build_provider(&responses_config(&stream_server)).unwrap();
    let cancel = CancelToken::new();
    let mut seen = Vec::new();
    let error = stream_provider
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
}

#[test]
fn responses_stream_failure_event_maps_error() {
    let server = MockServer::start(|_request, _index| {
        MockResponse::sse(format!(
            "data: {}\n\n",
            json!({"type":"response.failed","response":{"error":{"message":"upstream failed","code":"server_error"}}})
        ))
    });
    let provider = build_provider(&responses_config(&server)).unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        ..ChatRequest::default()
    };
    let error = provider
        .stream(&request, &CancelToken::new(), &mut |_event| Ok(()))
        .unwrap_err();
    assert_eq!(error.code, ProviderErrorCode::Server);
    assert!(error.message.contains("upstream failed"));
}
