use busbar_translator::{
    claude::usage::{claude_usage_to_openai, parse_claude_usage, parse_openai_usage},
    shared::{
        content_strip::strip_content_types,
        sanitize::sanitize_tool_args,
        schema::{clean_parameters_schema, sanitize_openai_tools},
        tool_schema::normalize_tool_schemas,
    },
};
use serde_json::{Value, json};

#[test]
fn schema_cleanup_strips_unknown_constraint_and_validates_required_names() {
    let cleaned = clean_parameters_schema(&json!({
        "type":"object","uniqueItems":true,"multipleOf":2,"contains":{"type":"string"},
        "unevaluatedProperties":false,"contentSchema":{"type":"string"},
        "properties":{"opts":{},"name":{"type":"string"}},"required":["name","missing"]
    }));
    let text = cleaned.to_string();
    for unsupported in [
        "uniqueItems",
        "multipleOf",
        "contains",
        "unevaluatedProperties",
        "contentSchema",
    ] {
        assert!(!text.contains(unsupported), "{text}");
    }
    assert_eq!(cleaned["required"], json!(["name"]));
    assert_eq!(cleaned["properties"]["opts"]["type"], "object");

    let tools = json!({"tools":[{"type":"function","function":{"name":"find","parameters":{"type":"object","uniqueItems":true,"properties":{"q":{"type":"string"}}}}}]});
    let sanitized = sanitize_openai_tools(tools.to_string().as_bytes()).unwrap();
    assert!(
        !String::from_utf8(sanitized)
            .unwrap()
            .contains("uniqueItems")
    );
}

#[test]
fn provider_schema_normalization_strips_unique_items_and_preserves_clean_schema() {
    let tools = vec![
        json!({"type":"function","parameters":{"type":"object","uniqueItems":true,"properties":{"q":{"type":"string","enum":["a"]},"tags":{"type":"array","items":{"type":"string","uniqueItems":true}}}}}),
    ];
    let (normalized, removed) = normalize_tool_schemas("codex", &tools);
    assert_eq!(removed, 2);
    assert!(!normalized[0].to_string().contains("uniqueItems"));
    assert!(normalized[0].to_string().contains("enum"));

    let clean = vec![
        json!({"type":"function","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}),
    ];
    let (same, removed) = normalize_tool_schemas("codex", &clean);
    assert_eq!(removed, 0);
    assert_eq!(same, clean);
}

#[test]
fn usage_readers_preserve_cache_and_reasoning_breakdowns() {
    let claude = json!({"input_tokens":100,"cache_read_input_tokens":20,"cache_creation":{"ephemeral_5m_input_tokens":5},"output_tokens":12});
    let parsed = parse_claude_usage(&claude);
    assert_eq!(parsed.prompt_tokens, 125);
    assert_eq!(parsed.cached_tokens, 20);
    assert_eq!(parsed.cache_creation_tokens, 5);
    assert_eq!(claude_usage_to_openai(&claude)["prompt_tokens"], 125);

    let openai = json!({"prompt_tokens":50,"completion_tokens":10,"prompt_tokens_details":{"cached_tokens":7},"completion_tokens_details":{"reasoning_tokens":3},"input_tokens_details":{"cache_creation_tokens":2}});
    let parsed = parse_openai_usage(&openai);
    assert_eq!(parsed.prompt_tokens, 50);
    assert_eq!(parsed.cached_tokens, 7);
    assert_eq!(parsed.cache_creation_tokens, 2);
    assert_eq!(parsed.reasoning_tokens, 3);
}

#[test]
fn sanitizers_retain_valid_values_and_remove_requested_content_types() {
    let fixed = sanitize_tool_args("unknown", r#"{"path":"x"}"#);
    assert_eq!(
        serde_json::from_str::<Value>(&fixed).unwrap(),
        json!({"path":"x"})
    );
    let mut body = json!({"messages":[{"role":"user","content":[{"type":"text","text":"keep"},{"type":"image","url":"x"}]}]});
    assert!(strip_content_types(&mut body, &["image"]));
    assert_eq!(
        body["messages"][0]["content"],
        json!([{"type":"text","text":"keep"}])
    );
}
