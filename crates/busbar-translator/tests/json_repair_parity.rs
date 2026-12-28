use busbar_translator::{
    claude::translate_openai_response_to_claude,
    shared::json_repair::{is_valid_json, repair_truncated_json, safe_tool_call_input},
};
use serde_json::{Value, json};

#[test]
fn test_repair_truncated_json() {
    let cases = [
        ("already valid", r#"{"command":"ls -la"}"#, "command"),
        (
            "truncated inside string literal",
            r#"{"command":"cat << 'EOF'\nsome script content"#,
            "command",
        ),
        ("truncated after key", r#"{"command":"#, "command"),
        (
            "truncated after comma",
            r#"{"command":"echo hi","#,
            "command",
        ),
        (
            "nested object and array truncated",
            r#"{"outer":{"arr":[{"id":1},{"id":2"#,
            "outer",
        ),
        (
            "trailing escape in string",
            r#"{"command":"echo \"hello\\"#,
            "command",
        ),
    ];
    for (name, input, key) in cases {
        let repaired = repair_truncated_json(input);
        let parsed: Value = serde_json::from_str(&repaired)
            .unwrap_or_else(|error| panic!("{name}: {repaired:?}: {error}"));
        assert!(
            parsed.get(key).is_some(),
            "{name}: missing {key} in {repaired}"
        );
    }
}

// go: internal/translator/json_repair_test.go::TestTranslateOpenAIToClaude_TruncatedToolArgs
#[test]
fn test_translate_openai_to_claude_truncated_tool_args() {
    let command = format!(
        "{{\"command\":\"cat << 'EOF'\\n{}",
        "long script line\\n".repeat(1000)
    );
    let response = json!({
        "id":"chatcmpl-trunc",
        "model":"gpt-4o",
        "choices":[{"index":0,"message":{"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"Bash","arguments":command}}]},"finish_reason":"length"}],
        "usage":{"prompt_tokens":100,"completion_tokens":4096}
    });

    let translated = translate_openai_response_to_claude(&response);
    let content = translated["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "tool_use");
    assert!(
        content[0]["input"]["command"]
            .as_str()
            .unwrap()
            .starts_with("cat << 'EOF'")
    );
}

#[test]
fn test_safe_tool_call_input_always_valid() {
    for input in [
        "",
        "   ",
        "null",
        "not json at all",
        r#"{"unclosed":"string"#,
        r#"{"arr":[1,2,"#,
        r#"{"nested":{"a":"#,
        r#"{"command":"echo \"test\\"#,
    ] {
        let value = safe_tool_call_input(input);
        assert!(
            is_valid_json(&value.to_string()),
            "{input:?} produced {value}"
        );
    }
}
