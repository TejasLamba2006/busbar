use busbar_core::sse::SseEvent;
use busbar_translator::{
    StreamTranslator,
    claude::{
        ClaudeToOpenAiStream, default_tool_types, drop_claude_code_identity,
        lift_mid_array_system_turns, should_use_mid_conversation_system,
        translate_claude_to_openai_request, translate_openai_to_claude_request,
    },
};
use serde_json::{Value, json};

#[test]
fn openai_tool_choice_policy_and_claude_round_trip_preserve_call_ids() {
    let chat = json!({
        "model":"claude-test","tool_choice":{"type":"tool","name":"search"},
        "messages":[
            {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"search","arguments":"{\"q\":\"x\"}"}}]},
            {"role":"tool","tool_call_id":"call_1","content":"result"}
        ],
        "tools":[{"type":"function","function":{"name":"search","description":"Search","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}}]
    });
    let claude = translate_openai_to_claude_request(&chat);
    assert_eq!(claude["tool_choice"]["type"], "auto");
    assert_eq!(claude["messages"][0]["content"][0]["id"], "call_1");
    assert_eq!(claude["messages"][1]["content"][0]["tool_use_id"], "call_1");
    assert_eq!(claude["tools"][0]["name"], "search");

    let reverse = translate_claude_to_openai_request(&claude);
    assert_eq!(reverse["tool_choice"], "auto");
    assert_eq!(reverse["messages"][0]["tool_calls"][0]["id"], "call_1");
}

#[test]
fn test_should_use_mid_conversation_system() {
    let supported = json!({
        "system":"root","tools":[{"name":"read"}],
        "messages":[{"role":"user","content":"first"},{"role":"system","content":"reminder"}]
    });
    assert!(should_use_mid_conversation_system(
        &supported,
        "claude-opus-5"
    ));
    assert!(!should_use_mid_conversation_system(
        &supported,
        "claude-3-haiku"
    ));
    let missing_tools = json!({"system":"root","messages":[{"role":"user","content":"first"},{"role":"system","content":"reminder"}]});
    assert!(!should_use_mid_conversation_system(
        &missing_tools,
        "claude-opus-5"
    ));
}

#[test]
fn test_sanitize_claude_passthrough_for_keeps_mid_conversation_system_on_claude() {
    let mut body = json!({"system":"root","tools":[{"name":"read"}],"messages":[{"role":"user","content":"first"},{"role":"system","content":"reminder"}]});
    assert!(!lift_mid_array_system_turns(
        &mut body,
        "claude-opus-5",
        "claude"
    ));
    assert_eq!(body["messages"][1]["role"], "system");
}

#[test]
fn claude_default_types_and_identity_prefix_cleanup_keep_explicit_contract() {
    let source = json!({"tools":[{"name":"lookup"},{"name":"computer","type":"computer_use"}]});
    let typed = default_tool_types(&source);
    assert_eq!(typed["tools"][0]["type"], "custom");
    assert_eq!(typed["tools"][1]["type"], "computer_use");
    let source = json!({"system":[{"type":"text","text":"You are Claude Code, version x"},{"type":"text","text":"caller prompt"}]});
    let cleaned = drop_claude_code_identity(&source);
    assert_eq!(cleaned["system"].as_array().unwrap().len(), 1);
    assert_eq!(cleaned["system"][0]["text"], "caller prompt");
}

#[test]
fn claude_cache_anchor_marks_last_eligible_tool_and_clears_deferred_marker() {
    let source = json!({"tools":[
        {"name":"a"},{"name":"b"},{"name":"mcp__x__y","defer_loading":true,"cache_control":{"type":"ephemeral"}}
    ],"messages":[{"role":"user","content":"hi"}]});
    let anchored = busbar_translator::claude::anchor_claude_cache(&source, 100, "5m");
    assert!(anchored["tools"][0].get("cache_control").is_none());
    assert_eq!(anchored["tools"][1]["cache_control"]["type"], "ephemeral");
    assert!(anchored["tools"][2].get("cache_control").is_none());
}

#[test]
fn claude_stream_structured_tool_is_emitted_as_text_not_function_call() {
    let mut stream = ClaudeToOpenAiStream::new();
    stream.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_1","model":"claude-sonnet-4-5","usage":{"input_tokens":10,"output_tokens":0}}}"#));
    let start = stream.feed(SseEvent::data(r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"busbar_structured_output","input":{}}}"#));
    assert!(
        start
            .iter()
            .any(|event| event.data.contains("\"content\":\"\""))
    );
    assert!(start.iter().all(|event| !event.data.contains("tool_calls")));
    let delta = stream.feed(SseEvent::data(r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"answer\":42}"}}"#));
    assert!(delta.iter().any(|event| event.data.contains("answer")));
    assert!(delta.iter().all(|event| !event.data.contains("tool_calls")));
    let finish = stream.feed(SseEvent::data(r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}"#));
    assert!(
        finish
            .iter()
            .any(|event| event.data.contains("\"finish_reason\":\"stop\""))
    );
}

#[test]
fn claude_request_json_image_and_document_blocks_become_openai_parts() {
    let source = json!({"messages":[{"role":"user","content":[
        {"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGVsbG8="}},
        {"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"cGRm"}}
    ]}]});
    let converted = translate_claude_to_openai_request(&source);
    let content = &converted["messages"][0]["content"];
    assert_eq!(
        content[0].pointer("/image_url/url"),
        Some(&json!("data:image/png;base64,aGVsbG8="))
    );
    assert_eq!(
        content[1].pointer("/file/file_data"),
        Some(&json!("data:application/pdf;base64,cGRm"))
    );
}

#[test]
fn claude_request_output_does_not_mutate_source() {
    let source =
        json!({"model":"gpt-4","messages":[{"role":"user","content":"hello"}],"max_tokens":4});
    let snapshot: Value = source.clone();
    let _ = translate_claude_to_openai_request(&source);
    assert_eq!(source, snapshot);
}
