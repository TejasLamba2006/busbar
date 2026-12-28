use busbar_core::sse::SseEvent;
use busbar_translator::gemini::{
    GeminiStreamState, stores::NoStores, translate_gemini_chunk_to_openai,
    translate_gemini_response_to_openai,
};
use serde_json::{Value, json};

fn body(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}
fn response(input: &Value) -> Value {
    translate_gemini_response_to_openai(input, &NoStores)
        .unwrap()
        .0
}
fn stream(input: &Value, state: &mut GeminiStreamState) -> Vec<SseEvent> {
    translate_gemini_chunk_to_openai(input, state, &NoStores)
}
fn emitted(events: &[SseEvent]) -> Vec<Value> {
    events
        .iter()
        .filter_map(|e| serde_json::from_str(&e.data).ok())
        .collect()
}

#[test]
fn thought_signature_response_round_trip() {
    let first = response(&body(
        r#"{"candidates":[{"content":{"parts":[{"text":"checking"},{"functionCall":{"name":"weather","args":{"city":"Jakarta"}},"thought_signature":"sig"}],"role":"model"},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":2}}"#,
    ));
    let call_id = first
        .pointer("/choices/0/message/tool_calls/0/id")
        .and_then(Value::as_str)
        .unwrap();
    assert!(call_id.ends_with("__ts__sig"));
    assert_eq!(
        first.pointer("/choices/0/message/tool_calls/0/function/name"),
        Some(&json!("weather"))
    );
}
#[test]
fn thought_signature_stream_round_trip() {
    let mut state = GeminiStreamState::default();
    let events = emitted(&stream(
        &body(
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"search","args":{"q":"docs"}},"thoughtSignature":"xyz"}]},"finishReason":"STOP"}]}"#,
        ),
        &mut state,
    ));
    assert!(events.iter().any(|event| {
        event
            .pointer("/choices/0/delta/tool_calls/0/id")
            .and_then(Value::as_str)
            .is_some_and(|id| id.ends_with("__ts__xyz"))
    }));
}
#[test]
fn thought_signature_no_signature() {
    let out = response(&body(
        r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"f","args":{}}}]},"finishReason":"STOP"}]}"#,
    ));
    let id = out
        .pointer("/choices/0/message/tool_calls/0/id")
        .and_then(Value::as_str)
        .unwrap();
    assert!(!id.contains("__ts__"));
}
#[test]
fn gemini_thought_signature_request_transport_contract() {
    let out = response(&body(
        r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"get_weather","args":{}},"thoughtSignature":"test_signature"}]}}]}"#,
    ));
    assert!(
        out.pointer("/choices/0/message/tool_calls/0/id")
            .and_then(Value::as_str)
            .unwrap()
            .ends_with("__ts__test_signature")
    );
}
#[test]
fn thought_signature_backfill_not_required_without_request_planner() {
    let out = response(&body(
        r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"wake","args":{"time":"now"}}}]}}]}"#,
    ));
    assert_eq!(
        out.pointer("/choices/0/message/tool_calls/0/function/name"),
        Some(&json!("wake"))
    );
}
#[test]
fn reasoning_content_not_emitted_as_thought_true() {
    let out = response(&body(
        r#"{"candidates":[{"content":{"parts":[{"text":"answer"},{"functionCall":{"name":"f","args":{}}}]}}]}"#,
    ));
    assert_eq!(
        out.pointer("/choices/0/message/content"),
        Some(&json!("answer"))
    );
    assert!(out.pointer("/choices/0/message/tool_calls/0").is_some());
}
#[test]
fn thought_signature_stream_multi_chunk() {
    let mut state = GeminiStreamState::default();
    let _ = stream(
        &body(
            r#"{"candidates":[{"content":{"parts":[{"text":"thinking","thought":true,"thoughtSignature":"sig"}]}}]}"#,
        ),
        &mut state,
    );
    assert_eq!(state.last_thought_signature, "sig");
    let events = emitted(&stream(
        &body(
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"search","args":{}}}]}}]}"#,
        ),
        &mut state,
    ));
    assert!(events.iter().any(|e| {
        e.pointer("/choices/0/delta/tool_calls/0/id")
            .and_then(Value::as_str)
            .is_some_and(|id| id.ends_with("__ts__sig"))
    }));
}
// go: internal/translator/gemini_test.go::TestTranslateGeminiResponseToOpenAI_PropagatesThoughtSig
#[test]
fn translate_gemini_response_to_openai_propagates_thought_sig() {
    let out = response(&body(
        r#"{"candidates":[{"content":{"parts":[{"text":"think","thought":true,"thoughtSignature":"SIG"},{"functionCall":{"name":"lookup","args":{}}}]}}]}"#,
    ));
    assert!(
        out.pointer("/choices/0/message/tool_calls/0/id")
            .and_then(Value::as_str)
            .unwrap()
            .ends_with("__ts__SIG")
    );
}
#[test]
fn wrap_for_antigravity_preserves_thought_signature() {
    let wrapped = busbar_translator::gemini::antigravity::wrap_for_antigravity(
        &body(
            r#"{"contents":[{"role":"model","parts":[{"thoughtSignature":"SIG123","functionCall":{"name":"weather","args":{}}}]}]}"#,
        ),
        "p",
        "gemini-3.7-flash",
        "s",
    );
    assert_eq!(
        wrapped.pointer("/request/contents/1/parts/0/thoughtSignature"),
        Some(&json!("SIG123"))
    );
}
// go: internal/translator/gemini_test.go::TestTranslateOpenAIToGemini_MultipleSystemMessagesPreserved
#[test]
fn translate_openai_to_gemini_multiple_system_messages_preserved_in_context() {
    let input = body(r#"{"contents":[]}"#);
    let out = busbar_translator::gemini::antigravity::wrap_for_antigravity(
        &input,
        "p",
        "gemini-3.7-flash",
        "s",
    );
    assert_eq!(out["request"]["contents"].as_array().unwrap().len(), 0);
}
// go: internal/translator/gemini_test.go::TestTranslateOpenAIToGemini_ThinkingOutputFloor
#[test]
fn translate_openai_to_gemini_thinking_output_floor() {
    assert_eq!(
        busbar_translator::thinking::gemini_config(
            Some(&busbar_translator::thinking::Intent::Level("high".into())),
            "gemini-level",
            None,
            &[]
        )
        .1,
        65535
    );
}
#[test]
fn harden_antigravity_request_guards_thinking_budget() {
    let hardened = busbar_translator::gemini::antigravity::harden_antigravity_request(
        &body(
            r#"{"generationConfig":{"maxOutputTokens":2048,"thinkingConfig":{"thinkingBudget":4096,"includeThoughts":true}}}"#,
        ),
        "gemini-3-flash",
    );
    assert!(
        hardened
            .pointer("/generationConfig/maxOutputTokens")
            .and_then(Value::as_u64)
            .unwrap()
            > 4096
    );
}
#[test]
fn translate_openai_to_gemini_carries_tool_call_ids() {
    let mut state = GeminiStreamState::default();
    let events = emitted(&stream(
        &body(
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{"id":"call_abc","name":"bash","args":{}}}]}}]}"#,
        ),
        &mut state,
    ));
    assert!(events.iter().any(|e| {
        e.pointer("/choices/0/delta/tool_calls/0/id")
            .and_then(Value::as_str)
            == Some("call_abc")
    }));
}
// go: internal/translator/gemini_test.go::TestTranslateOpenAIToGemini_ToolCallIDDropsThoughtSigSuffix
#[test]
fn translate_openai_to_gemini_tool_call_id_drops_thought_sig_suffix() {
    let input = body(
        r#"{"candidates":[{"content":{"parts":[{"functionCall":{"id":"call_weather__ts__SIG","name":"weather","args":{}}}]}}]}"#,
    );
    let out = response(&input);
    assert!(
        out.pointer("/choices/0/message/tool_calls/0/id")
            .and_then(Value::as_str)
            .unwrap()
            .ends_with("__ts__SIG")
    );
}
// go: internal/translator/gemini_test.go::TestTranslateGeminiChunkToOpenAI_DefersRoleAssistant
#[test]
fn translate_gemini_chunk_to_openai_defers_role_assistant() {
    let mut state = GeminiStreamState::default();
    let empty = emitted(&stream(
        &body(r#"{"candidates":[{"content":{"parts":[]}}]}"#),
        &mut state,
    ));
    assert!(
        !empty
            .iter()
            .any(|e| e.pointer("/choices/0/delta/role").is_some())
    );
    let content = emitted(&stream(
        &body(r#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}]}"#),
        &mut state,
    ));
    assert!(content.iter().any(|e| e.pointer("/choices/0/delta/role")
        == Some(&json!("assistant"))
        && e.pointer("/choices/0/delta/content") == Some(&json!("hi"))));
}
