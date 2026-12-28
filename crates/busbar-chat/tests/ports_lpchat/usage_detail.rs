use busbar_chat::usage_log::{DetailRowInput, LoggedMessage, request_detail_row};
use serde_json::json;

// go: internal/handlers/chat/request_detail_row_test.go::TestRequestDetailRowKeepsTheStoredKeySet
#[test]
fn detail_row_keeps_the_stored_key_set_and_omits_empty_optional_members() {
    let input = DetailRowInput {
        id: "1-gpt-test".into(), provider: "openai".into(), model: "gpt-test".into(),
        connection_id: "conn-1".into(), api_key: "sk-mock-***".into(), status: "success".into(),
        messages: vec![LoggedMessage { role: "user".into(), content: "hi".into(), ..LoggedMessage::default() }],
        ..DetailRowInput::default()
    };
    let row = serde_json::to_value(request_detail_row(&input)).expect("detail row serializes");
    for key in ["id", "provider", "model", "requestedModel", "connectionId", "connName", "connEmail", "account", "apiKey", "combo", "protocol", "cacheSource", "status", "timestamp", "startedAt", "endedAt", "latency", "tokens", "cost", "request", "response"] {
        assert!(row.get(key).is_some(), "missing {key}: {row}");
    }
    assert!(row.get("anomalies").is_none());
    assert!(row.get("attempts").is_none());
    assert_eq!(row["request"]["messages"].as_array().map(Vec::len), Some(1));
}

// go: internal/handlers/chat/request_detail_tokens_test.go::TestRequestDetailLatencyKeepsTheStoredShape
#[test]
fn detail_latency_keeps_stored_shape() {
    let input = DetailRowInput { ttft_ms: 5, total_ms: 42, ..DetailRowInput::default() };
    let row = serde_json::to_value(request_detail_row(&input)).expect("detail row serializes");
    assert_eq!(row["latency"], json!({"ttft":5,"total":42}));
}

// go: internal/handlers/chat/usage_test.go::TestExtractRequestMessagesToolCallsPreserved
#[test]
fn logged_tool_calls_keep_signatures_without_arguments() {
    let body = json!({"messages":[
        {"role":"assistant","content":"","tool_calls":[
            {"id":"call_1","type":"function","function":{"name":"terminal","arguments":r#"{"command":"grep socketFile"}"#}},
            {"id":"call_2","type":"function","function":{"name":"terminal","arguments":r#"{"command":"grep capabilityLen"}"#}}
        ]},
        {"role":"tool","content":"output","tool_call_id":"call_1"}
    ]});
    let logged = busbar_chat::usage_log::extract_messages_for_logging(body.to_string().as_bytes());
    assert_eq!(logged.len(), 2);
    let signatures = logged[0].tool_calls.split(',').collect::<Vec<_>>();
    assert_eq!(signatures.len(), 2);
    assert!(signatures.iter().all(|value| value.starts_with("terminal#")));
    assert_ne!(signatures[0], signatures[1]);
    assert!(logged[1].tool_calls.is_empty());
    assert!(!logged[0].tool_calls.contains("grep"));
    // Identical arguments hash identically (that makes the stuck-loop claim checkable); distinct ones do not.
    use busbar_chat::log_content::tool_call_signature as signature;
    assert_ne!(signature("terminal", r#"{"command":"grep socketFile"}"#), signature("terminal", r#"{"command":"grep capabilityLen"}"#));
    assert_eq!(signature("terminal", r#" {"command":"grep socketFile"} "#), signature("terminal", r#"{"command":"grep socketFile"}"#), "whitespace-only difference must not change the hash");
    assert_eq!(logged[0].tool_calls.split(',').next(), Some(signature("terminal", r#"{"command":"grep socketFile"}"#).as_str()));
}


