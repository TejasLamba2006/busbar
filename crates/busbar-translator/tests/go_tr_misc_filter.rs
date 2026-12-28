use busbar_translator::gemini::antigravity::wrap_for_antigravity;
use busbar_translator::gemini::opencode::apply_fingerprint_system_prompt;
use busbar_translator::shared::openai_filter::{FilterError, FilterOptions, filter_openai_format};
use serde_json::{Value, json};

/// Runs the filter; an emptied message list is reported as `NoMessages` but the body is still shaped.
fn filter_with(mut body: Value, options: FilterOptions) -> Value {
    let _ = filter_openai_format(&mut body, options);
    body
}

fn filter(body: Value) -> Value {
    filter_with(body, FilterOptions::default())
}

// go: internal/translator/openai_filter_test.go::TestFilterToOpenAIFormat
#[test]
fn filter_to_openai_format() {
    // messages missing returns identical
    let mut body = json!({"model": "m"});
    assert_eq!(
        filter_openai_format(&mut body, FilterOptions::default()),
        Ok(false)
    );
    assert_eq!(body, json!({"model": "m"}));

    // developer becomes system
    let out = filter(json!({"messages": [{"role": "developer", "content": "be nice"}]}));
    assert_eq!(out["messages"][0]["role"], "system");

    // thinking blocks dropped, signature stripped
    let out = filter(json!({"messages": [{"role": "assistant", "content": [
        {"type": "thinking", "thinking": "hmm"},
        {"type": "redacted_thinking", "data": "x"},
        {"type": "text", "text": "hi", "signature": "sig", "cache_control": {}},
        {"type": "tool_use", "id": "1"}]}]}));
    let parts = out["messages"][0]["content"].as_array().unwrap();
    assert!(parts.len() == 1 && parts[0]["type"] == "text", "{parts:?}");
    assert!(parts[0].get("signature").is_none(), "signature kept");

    // all dropped message removed by empty filter
    let out = filter(json!({"messages": [
        {"role": "assistant", "content": [{"type": "thinking", "thinking": "hmm"}]},
        {"role": "user", "content": "hi"}]}));
    let messages = out["messages"].as_array().unwrap();
    assert!(
        messages.len() == 1 && messages[0]["role"] == "user",
        "{messages:?}"
    );

    // empty tools deleted
    let out = filter(json!({"messages": [{"role": "user", "content": "hi"}], "tools": []}));
    assert!(out.get("tools").is_none(), "tools kept: {out}");

    // claude tools normalised
    let out = filter(
        json!({"messages": [{"role": "user", "content": "hi"}], "tools": [
        {"name": "w", "description": "d", "input_schema": {"type": "object"}},
        {"functionDeclarations": [{"name": "g", "parameters": {"type": "object"}}]}]}),
    );
    let tools = out["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2, "{tools:?}");
    assert!(
        tools[0]["type"] == "function" && tools[0]["function"]["name"] == "w",
        "{}",
        tools[0]
    );

    // tool_choice normalised
    let out = filter(
        json!({"messages": [{"role": "user", "content": "hi"}], "tool_choice": {"type": "any"}}),
    );
    assert_eq!(out["tool_choice"], "required");
    let out = filter(
        json!({"messages": [{"role": "user", "content": "hi"}], "tool_choice": {"type": "tool", "name": "w"}}),
    );
    assert_eq!(out["tool_choice"]["function"]["name"], "w");

    // tool_result kept
    let out = filter(
        json!({"messages": [{"role": "user", "content": [{"type": "tool_result", "tool_use_id": "1", "content": "ok"}]}]}),
    );
    let parts = out["messages"][0]["content"].as_array().unwrap();
    assert!(
        parts.len() == 1 && parts[0]["type"] == "tool_result",
        "{parts:?}"
    );

    // top-level dialect keys pass through: removing them is thinking.strip's job
    let out = filter(json!({
        "model": "m", "reasoning_effort": "high", "thinking": {"type": "enabled"},
        "reasoning": {"effort": "high"}, "output_config": {"effort": "high"},
        "enable_thinking": true, "params": {"reasoning_effort": "high"},
        "messages": [{"role": "user", "content": "hi"}]}));
    for key in [
        "reasoning_effort",
        "thinking",
        "reasoning",
        "output_config",
        "enable_thinking",
        "params",
    ] {
        assert!(out.get(key).is_some(), "{key} dropped by the OpenAI filter");
    }
    assert!(
        out["params"].get("reasoning_effort").is_some(),
        "params.reasoning_effort dropped"
    );

    // assistant tool_calls keeps the calls and drops the thinking block
    let out = filter(
        json!({"messages": [{"role": "assistant", "tool_calls": [{"id": "1"}], "content": [
        {"type": "thinking", "thinking": "hmm"}, {"type": "text", "text": "hi"}]}]}),
    );
    let message = &out["messages"][0];
    assert!(
        message.get("tool_calls").is_some(),
        "tool_calls dropped: {message}"
    );
    let parts = message["content"].as_array().unwrap();
    assert!(parts.len() == 1 && parts[0]["type"] == "text", "{parts:?}");

    // assistant tool_calls with only thinking gets an empty text block
    let out = filter(json!({"messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "tool_calls": [{"id": "1"}], "content": [{"type": "thinking", "thinking": "hmm"}]},
        {"role": "tool", "tool_call_id": "1", "content": "ok"}]}));
    let messages = out["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3, "the tool_calls turn must be kept");
    assert!(messages[1].get("tool_calls").is_some(), "{}", messages[1]);
    let parts = messages[1]["content"].as_array().unwrap();
    assert!(parts.len() == 1 && parts[0]["type"] == "text", "{parts:?}");

    // cache_control is stripped unless the provider keeps it; signature always is
    let body = json!({"messages": [{"role": "user", "content": [
        {"type": "text", "text": "hi", "signature": "sig", "cache_control": {"type": "ephemeral"}}]}]});
    let part = filter(body.clone())["messages"][0]["content"][0].clone();
    assert!(
        part.get("cache_control").is_none(),
        "cache_control must be stripped by default: {part}"
    );
    assert!(
        part.get("signature").is_none(),
        "signature must always be stripped: {part}"
    );
    let part = filter_with(
        body,
        FilterOptions {
            preserve_cache_control: true,
            ..Default::default()
        },
    )["messages"][0]["content"][0]
        .clone();
    assert!(
        part.get("cache_control").is_some(),
        "a provider that keeps cache_control must keep it: {part}"
    );
    assert!(
        part.get("signature").is_none(),
        "signature must always be stripped: {part}"
    );

    // user thinking-only message dropped
    let mut body = json!({"messages": [{"role": "user", "content": [
        {"type": "thinking", "thinking": "hmm"}, {"type": "redacted_thinking", "data": "d"}]}]});
    assert_eq!(
        filter_openai_format(&mut body, FilterOptions::default()),
        Err(FilterError::NoMessages)
    );
    assert_eq!(
        body["messages"],
        json!([]),
        "the emptied message must be removed"
    );

    // user with missing or null content dropped
    let out = filter(json!({"messages": [
        {"role": "user"}, {"role": "user", "content": null}, {"role": "user", "content": "hi"}]}));
    let messages = out["messages"].as_array().unwrap();
    assert!(
        messages.len() == 1 && messages[0]["content"] == "hi",
        "{messages:?}"
    );
}

// go: internal/translator/openai_filter_determinism_test.go::TestWrapForAntigravityIsDeterministic
#[test]
fn wrap_for_antigravity_inner_request_is_deterministic() {
    let body = json!({
        "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
        "tools": [{"functionDeclarations": [{
            "name": "search_code", "description": "search codebase",
            "parameters": {"type": "object",
                "properties": {"query": {"type": "string"}, "limit": {"type": "integer"}},
                "required": ["query"]}}]}]
    });
    let first = wrap_for_antigravity(&body, "proj-1", "gemini-2.5-pro", "")["request"].to_string();
    for i in 0..50 {
        let got =
            wrap_for_antigravity(&body, "proj-1", "gemini-2.5-pro", "")["request"].to_string();
        assert_eq!(got, first, "inner request not deterministic on run {i}");
    }
}

// go: internal/translator/openai_filter_determinism_test.go::TestInjectOpenCodeEnvMarkerIsDeterministic
#[test]
fn opencode_env_marker_injection_is_deterministic() {
    let body = br#"{"model":"deepseek-v4.1","messages":[{"role":"user","content":"hello"}],"max_tokens":100,"temperature":0.7}"#;
    let first = apply_fingerprint_system_prompt(body);
    for i in 0..50 {
        assert_eq!(
            apply_fingerprint_system_prompt(body),
            first,
            "output not deterministic on run {i}"
        );
    }
}
