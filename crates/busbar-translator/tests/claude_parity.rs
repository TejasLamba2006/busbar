use busbar_core::sse::SseEvent;
use busbar_translator::{
    StreamTranslator,
    claude::{
        ClaudeToOpenAiStream, anchor_claude_cache, carry_structured_output,
        ensure_trailing_user_turn, is_contentful_block, is_valid_claude_signature,
        sanitize_request, sanitize_tool_id, translate_claude_response_to_openai,
        translate_claude_to_openai_request_for,
    },
};
use serde_json::{Value, json};

#[test]
fn claude_sanitizer_drops_foreign_keys_and_preserves_unknown_keys_and_turns() {
    let source = json!({
        "model":"claude-sonnet-4-5",
        "messages":[
            {"role":"user","content":[{"type":"text","text":"list files"}],"cache_config":{"ttl":1}},
            {"role":"assistant","reasoning_content":"internal","content":[{"type":"tool_use","id":"toolu_1","name":"bash","input":{"command":"ls"}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"README.md"}]}
        ]
    });
    let sanitized = sanitize_request(&source, false);
    let messages = sanitized["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["cache_config"]["ttl"], 1);
    assert!(messages[1].get("reasoning_content").is_none());
    assert_eq!(messages[1]["content"][0]["type"], "tool_use");
    assert_eq!(messages[2]["content"][0]["tool_use_id"], "toolu_1");
}

#[test]
fn claude_trailing_turn_repair_preserves_prefill_and_fills_empty_user_tail() {
    let body = json!({"messages":[{"role":"user","content":"question"},{"role":"assistant","content":"answer"}]});
    let repaired = ensure_trailing_user_turn(&body, false);
    assert_eq!(repaired["messages"].as_array().unwrap().len(), 3);
    assert_eq!(repaired["messages"][2]["role"], "user");
    assert_eq!(ensure_trailing_user_turn(&body, true), body);

    let empty_user = json!({"messages":[{"role":"user","content":"  "}]});
    let repaired = ensure_trailing_user_turn(&empty_user, false);
    assert_eq!(repaired["messages"][0]["content"][0]["text"], "Continue.");
}

#[test]
fn claude_tool_ids_are_stable_and_rewritten_to_accepted_alphabet() {
    assert_eq!(sanitize_tool_id("toolu_abc-123"), "toolu_abc-123");
    let first = sanitize_tool_id("foreign/id:1");
    assert_eq!(first, sanitize_tool_id("foreign/id:1"));
    assert!(first.starts_with("toolu_"));
    assert!(
        first
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    );

    let body = json!({"messages":[
        {"role":"assistant","content":[{"type":"tool_use","id":"call/one","name":"run","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"call/one","content":"ok"}]}
    ]});
    let sanitized = sanitize_request(&body, false);
    let id = sanitized["messages"][0]["content"][0]["id"]
        .as_str()
        .unwrap();
    assert_eq!(sanitized["messages"][1]["content"][0]["tool_use_id"], id);
}

#[test]
fn claude_cache_anchor_skips_deferred_tools_and_caps_markers() {
    let body = json!({
        "system":[{"type":"text","text":"system"}],
        "tools":[{"name":"a"},{"name":"b"},{"name":"mcp_deferred","defer_loading":true}],
        "messages":[
            {"role":"user","content":[{"type":"text","text":"u1","cache_control":{"type":"ephemeral"}}]},
            {"role":"assistant","content":[{"type":"text","text":"a1","cache_control":{"type":"ephemeral"}}]},
            {"role":"user","content":[{"type":"text","text":"u2","cache_control":{"type":"ephemeral"}}]},
            {"role":"assistant","content":[{"type":"text","text":"a2","cache_control":{"type":"ephemeral"}}]}
        ]
    });
    let anchored = anchor_claude_cache(&body, 100, "5m");
    assert_eq!(anchored["tools"][1]["cache_control"]["type"], "ephemeral");
    assert!(anchored["tools"][2].get("cache_control").is_none());
    assert_eq!(anchored["system"][0]["cache_control"]["type"], "ephemeral");
    for index in 0..2 {
        assert!(
            anchored["messages"][index]["content"][0]
                .get("cache_control")
                .is_none()
        );
    }
    for index in 2..4 {
        assert!(
            anchored["messages"][index]["content"][0]
                .get("cache_control")
                .is_some()
        );
    }
    let marker_count = anchored["system"]
        .as_array()
        .unwrap()
        .iter()
        .chain(anchored["tools"].as_array().unwrap())
        .chain(
            anchored["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|msg| msg["content"].as_array().unwrap()),
        )
        .filter(|item| item.get("cache_control").is_some())
        .count();
    assert_eq!(marker_count, 4);
}

#[test]
fn claude_cache_normalizes_single_block_content_and_ttl() {
    let body = json!({"messages":[{"role":"user","content":{"type":"text","text":"hello","cache_control":{"type":"ephemeral"}}}]});
    let anchored = anchor_claude_cache(&body, 100, "1h");
    assert_eq!(
        anchored["messages"][0]["content"].as_array().unwrap().len(),
        1
    );
    assert_eq!(anchored["messages"][0]["content"][0]["text"], "hello");
    assert!(
        anchored["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );
}

#[test]
fn claude_cache_deferred_tools_and_explicit_ttl_keep_expected_markers() {
    let deferred = json!({"tools":[
        {"name":"mcp_a","defer_loading":true,"cache_control":{"type":"ephemeral"}},
        {"name":"mcp_b","defer_loading":true}
    ],"messages":[{"role":"user","content":"hi"}]});
    let anchored = anchor_claude_cache(&deferred, 100, "5m");
    assert!(anchored["tools"][0].get("cache_control").is_none());
    assert!(anchored["tools"][1].get("cache_control").is_none());

    let ttl = anchor_claude_cache(&json!({"system":[{"type":"text","text":"s"}]}), 100, "1h");
    assert_eq!(ttl["system"][0]["cache_control"]["ttl"], "1h");
}

#[test]
fn claude_request_maps_gpt6_token_limit_and_preserves_other_model_field() {
    let gpt6 =
        json!({"model":"gpt-6.1","max_tokens":2048,"messages":[{"role":"user","content":"hi"}]});
    let converted = translate_claude_to_openai_request_for(&gpt6, "", "");
    assert!(converted.get("max_tokens").is_none());
    assert_eq!(converted["max_completion_tokens"], 2048);

    let other =
        json!({"model":"some-other","max_tokens":128,"messages":[{"role":"user","content":"hi"}]});
    let converted = translate_claude_to_openai_request_for(&other, "", "");
    assert!(converted.get("max_completion_tokens").is_none());
    assert_eq!(converted["max_tokens"], 128);
}

#[test]
fn claude_structured_output_is_carried_to_system_and_content_blocks_are_classified() {
    let body = json!({"system":"follow rules","response_format":{"type":"json_schema","json_schema":{"schema":{"type":"object"}}}});
    let converted = carry_structured_output(&body);
    assert!(
        converted["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "busbar_structured_output")
    );
    assert!(converted["tool_choice"]["name"] == "busbar_structured_output");
    assert!(is_contentful_block(&json!({"type":"unknown","payload":1})));
    assert!(!is_contentful_block(&json!({"type":"text","text":"  "})));
    assert!(is_contentful_block(
        &json!({"type":"tool_result","content":[]})
    ));
}

#[test]
fn claude_signature_validation_accepts_supported_prefixes() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let inner = [0x0a, 0x04, b'C', b'A', b'Q', b'S'];
    let mut envelope = vec![0x0a, b"claude.ai 2026-01-08".len() as u8];
    envelope.extend_from_slice(b"claude.ai 2026-01-08");
    envelope.push(0x12);
    envelope.push(inner.len() as u8);
    envelope.extend_from_slice(&inner);
    let cais = format!("C{}", STANDARD.encode(envelope));
    assert!(is_valid_claude_signature(&cais));
    let encoded = STANDARD.encode([0x12, 1, 2, 3]);
    assert!(is_valid_claude_signature(&format!(
        "E{}",
        encoded.trim_start_matches('E')
    )));
    assert!(!is_valid_claude_signature("not-a-claude-signature"));
}

#[test]
fn claude_response_refusal_is_mapped_to_openai_refusal_marker() {
    let response = json!({
        "id":"msg_1","type":"message","role":"assistant","model":"claude-test",
        "content":[], "stop_reason":"refusal","usage":{"input_tokens":4,"output_tokens":0}
    });
    let converted = translate_claude_response_to_openai(&response);
    assert_eq!(converted["choices"][0]["finish_reason"], "content_filter");
}

#[test]
fn claude_structured_cleanup_does_not_mutate_input() {
    let source = json!({"system":"existing","output_config":{"format":{"type":"json_schema","schema":{"type":"object"}}}});
    let snapshot: Value = source.clone();
    let result = carry_structured_output(&source);
    assert_eq!(source, snapshot);
    assert!(result["system"].is_string());
}

#[test]
fn claude_stream_emits_role_tool_arguments_finish_usage_and_done() {
    let mut stream = ClaudeToOpenAiStream::new();
    let role = stream.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_123","model":"claude-sonnet-4-5","usage":{"input_tokens":15,"output_tokens":0}}}"#));
    assert!(
        role.iter()
            .any(|event| event.data.contains("\"role\":\"assistant\""))
    );
    let start = stream.feed(SseEvent::data(r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_abc","name":"calculator","input":{}}}"#));
    assert!(
        start
            .iter()
            .any(|event| event.data.contains("\"name\":\"calculator\""))
    );
    let delta = stream.feed(SseEvent::data(r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"expr\":\"1+1\"}"}}"#));
    assert!(delta.iter().any(|event| event.data.contains("expr")));
    let finish = stream.feed(SseEvent::data(r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":20}}"#));
    assert!(
        finish
            .iter()
            .any(|event| event.data.contains("\"finish_reason\":\"stop\""))
    );
    assert!(
        finish
            .iter()
            .any(|event| event.data.contains("\"completion_tokens\":20"))
    );
    let done = stream.feed(SseEvent::data(r#"{"type":"message_stop"}"#));
    assert!(done.iter().any(|event| event.data == "[DONE]"));
}

#[test]
fn claude_stream_refusal_emits_explanation_filter_finish_and_cached_usage() {
    let mut stream = ClaudeToOpenAiStream::new();
    stream.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_refusal","model":"claude-opus-5","content":[],"usage":{"input_tokens":637,"cache_creation_input_tokens":206779,"cache_read_input_tokens":0,"output_tokens":0}}}"#));
    let terminal = stream.feed(SseEvent::data(r#"{"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","explanation":"blocked by policy"}},"usage":{"input_tokens":637,"output_tokens":0}}"#));
    let joined = terminal
        .iter()
        .map(|event| event.data.as_str())
        .collect::<String>();
    assert!(joined.contains("content_filter"));
    assert!(joined.contains("blocked by policy"));
    assert!(joined.contains("prompt_tokens"));
}
