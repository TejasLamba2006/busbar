use super::*;
use serde_json::json;

fn sanitized(mut body: Value) -> Value {
    sanitize_body(&mut body);
    body
}

const REJECTED: [&str; 7] = [
    "client_metadata",
    "prompt_cache_key",
    "service_tier",
    "anthropic_beta",
    "thinking_budget",
    "user_id",
    "custom_field",
];

// go: internal/proxy/executor/nvidia_test.go::TestNormalizeNvidiaReasoning
#[test]
fn go_normalize_nvidia_reasoning() {
    for (name, message, expected) in [
        (
            "both fields present - keeps canonical reasoning_content, drops reasoning alias",
            json!({"role":"assistant","content":"","reasoning":"alias","reasoning_content":"canonical"}),
            json!({"role":"assistant","content":"","reasoning_content":"canonical"}),
        ),
        (
            "alias only - normalizes reasoning to reasoning_content",
            json!({"role":"assistant","content":"","reasoning":"alias only"}),
            json!({"role":"assistant","content":"","reasoning_content":"alias only"}),
        ),
        (
            "canonical only - untouched",
            json!({"role":"assistant","content":"","reasoning_content":"canonical only"}),
            json!({"role":"assistant","content":"","reasoning_content":"canonical only"}),
        ),
        (
            "empty canonical with alias - alias takes precedence",
            json!({"role":"assistant","content":"","reasoning":"alias value","reasoning_content":"   "}),
            json!({"role":"assistant","content":"","reasoning_content":"alias value"}),
        ),
        (
            "user message with reasoning - untouched",
            json!({"role":"user","content":"hello","reasoning":"user think"}),
            json!({"role":"user","content":"hello","reasoning":"user think"}),
        ),
    ] {
        let out = sanitized(json!({"messages": [message]}));
        assert_eq!(out["messages"][0], expected, "{name}");
    }
}

// go: internal/proxy/executor/nvidia_test.go::TestSanitizeNIMBodyStripsRejectedParams
#[test]
fn go_sanitize_nim_body_strips_rejected_params() {
    let out = sanitized(json!({
        "model": "meta/llama-3.3-70b-instruct",
        "messages": [
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": "hi", "reasoning": "thinking text"},
        ],
        "client_metadata": {"source": "claude-code"},
        "prompt_cache_key": "cache-123",
        "service_tier": "default",
        "anthropic_beta": ["tools-2024"],
        "thinking_budget": 1024,
        "user_id": "user-456",
        "custom_field": "test",
        "temperature": 0.7,
    }));
    for key in REJECTED {
        assert!(out.get(key).is_none(), "{key} must be stripped: {out}");
    }
    assert_eq!(out["temperature"], 0.7, "params NIM accepts must survive");
    assert_eq!(out["model"], "meta/llama-3.3-70b-instruct");
    assert_eq!(out["messages"].as_array().unwrap().len(), 2);
    let assistant = &out["messages"][1];
    assert!(assistant.get("reasoning").is_none(), "{assistant}");
    assert_eq!(assistant["reasoning_content"], "thinking text");
}

// go: internal/proxy/executor/nvidia_test.go::TestSanitizeNIMBodyLeavesCleanRequestUntouched
#[test]
fn go_sanitize_nim_body_leaves_clean_request_untouched() {
    // The Go body is raw bytes ("not json" passes through); the Rust request body is a parsed
    // value, so the byte-for-byte case is a value that is unchanged by sanitising.
    for body in [
        json!({"model":"m","messages":[{"role":"user","content":"hi"}]}),
        json!({"model":"m","messages":[]}),
        json!("not json"),
    ] {
        assert_eq!(sanitized(body.clone()), body);
    }
}

// go: internal/proxy/executor/nvidia_test.go::TestSanitizeNIMBodyKeepsCanonicalReasoning
#[test]
fn go_sanitize_nim_body_keeps_canonical_reasoning() {
    let out = sanitized(
        json!({"messages":[{"role":"assistant","content":"","reasoning":"alias","reasoning_content":"canonical"}]}),
    );
    let message = &out["messages"][0];
    assert!(message.get("reasoning").is_none(), "{message}");
    assert_eq!(message["reasoning_content"], "canonical");
}

// go: internal/proxy/executor/nvidia_schema_test.go::TestSanitizeNIMBodyCoercesSchemaNumbers
#[test]
fn go_sanitize_nim_body_coerces_schema_numbers() {
    let out = sanitized(json!({
        "model": "meta/llama-3.3-70b-instruct",
        "tools": [{"type": "function", "function": {"name": "search", "parameters": {
            "type": "object",
            "properties": {
                "limit": {"type": "integer", "minimum": "0", "maximum": "50"},
                "tags": {"type": "array", "items": {"type": "string"}, "minItems": "1", "maxItems": "12"},
                "blob": {"type": "string", "minLength": "1", "maxLength": " 64 "},
            },
        }}}],
    }));
    // The wire text shows whether 12 left as a number or stayed the string "12".
    let wire = serde_json::to_string(&out).unwrap();
    for want in [
        r#""maximum":50"#,
        r#""minimum":0"#,
        r#""minItems":1"#,
        r#""maxItems":12"#,
        r#""minLength":1"#,
        r#""maxLength":64"#,
    ] {
        assert!(
            wire.contains(want),
            "forwarded body is missing {want}\nbody: {wire}"
        );
    }
    assert!(
        !wire.contains(r#":\""#),
        "a quoted numeric constraint survived: {wire}"
    );
}

// go: internal/proxy/executor/nvidia_schema_test.go::TestSanitizeNIMBodyCoercionLeavesAmbiguousValuesAlone
#[test]
fn go_sanitize_nim_body_coercion_leaves_ambiguous_values_alone() {
    let out = sanitized(json!({
        "model": "meta/llama-3.3-70b-instruct",
        "tools": [{"type":"function","function":{"name":"f","parameters":{
            "type":"object",
            "properties":{"n":{"type":"number","exclusiveMinimum":true,"exclusiveMaximum":false,"multipleOf":"2","maxItems":"many"}}
        }}}],
    }));
    let wire = serde_json::to_string(&out).unwrap();
    for want in [
        r#""exclusiveMinimum":true"#,
        r#""exclusiveMaximum":false"#,
        r#""multipleOf":2"#,
        r#""maxItems":"many""#,
    ] {
        assert!(
            wire.contains(want),
            "forwarded body is missing {want}\nbody: {wire}"
        );
    }
}

// go: internal/proxy/executor/nvidia_schema_test.go::TestSanitizeNIMBodyCleanBodyUnchanged
#[test]
fn go_sanitize_nim_body_clean_body_unchanged() {
    let body = json!({"model":"meta/llama-3.3-70b-instruct","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"f","parameters":{"type":"object","properties":{"n":{"type":"number","multipleOf":2}}}}}]});
    assert_eq!(sanitized(body.clone()), body);
}

// go: internal/proxy/executor/nvidia_schema_test.go::TestSanitizeNIMBodyDropsMinimaxThinking
#[test]
fn go_sanitize_nim_body_drops_minimax_thinking() {
    for (model, dropped) in [
        ("minimaxai/minimax-m3.1-flash", true),
        ("MiniMaxAI/MiniMax-M3", true),
        ("meta/llama-3.3-70b-instruct", false),
    ] {
        let out = sanitized(
            json!({"model":model,"thinking":{"type":"enabled"},"messages":[{"role":"user","content":"hi"}]}),
        );
        assert_eq!(out.get("thinking").is_none(), dropped, "{model}: {out}");
    }
}

#[test]
fn nemotron_lightning_is_told_to_answer_with_content() {
    const MODEL: &str = "nvidia/nemotron-3.5-lightning-30b-a3b";
    for (kwargs, want) in [
        (Value::Null, json!({"force_nonempty_content": true})),
        (json!({"enable_thinking": false}), json!({"enable_thinking": false, "force_nonempty_content": true})),
        (json!({"force_nonempty_content": false}), json!({"force_nonempty_content": true})),
    ] {
        let out = sanitized(json!({"model": MODEL, "messages": [], "chat_template_kwargs": kwargs}));
        assert_eq!(out["chat_template_kwargs"], want);
    }
    assert!(sanitized(json!({"model": MODEL})).get("chat_template_kwargs").is_some());
    for model in ["nvidia/nemotron-3-super-120b-a12b", "nemotron-3.5-lightning-30b-a3b"] {
        assert!(sanitized(json!({"model": model})).get("chat_template_kwargs").is_none(), "{model}");
    }
}
