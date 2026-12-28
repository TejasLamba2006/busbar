use busbar_translator::claude::translate_claude_to_openai_request;
use serde_json::{Value, json};

// go: internal/translator/claude_openai_fields_test.go::TestTranslateClaudeToOpenAI_OptionalFieldValidation
#[test]
fn test_translate_claude_to_openai_optional_field_validation() {
    let cases = [
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":"4096","messages":[{"role":"user","content":"hi"}]}),
            None,
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":0,"messages":[{"role":"user","content":"hi"}]}),
            None,
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":-1,"messages":[{"role":"user","content":"hi"}]}),
            None,
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":null,"messages":[{"role":"user","content":"hi"}]}),
            None,
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":true,"messages":[{"role":"user","content":"hi"}]}),
            None,
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":1024,"messages":[{"role":"user","content":"hi"}]}),
            Some(1024),
            None,
            None,
            None,
        ),
        (
            json!({"model":"gpt-5.4","max_tokens":1024,"messages":[{"role":"user","content":"hi"}]}),
            None,
            Some(1024),
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"top_p":"0.9","messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"top_p":0.85,"messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            Some(0.85),
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"top_p":f64::INFINITY,"messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"top_p":null,"messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"stop_sequences":"","messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"stop_sequences":"END","messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            None,
            Some(json!("END")),
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"stop_sequences":["a","","b"],"messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            None,
            Some(json!(["a", "b"])),
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"stop_sequences":["",""],"messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"stop_sequences":null,"messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            None,
            None,
        ),
        (
            json!({"model":"claude-3-5-sonnet","max_tokens":16,"stop_sequences":[null,"END",123,""],"messages":[{"role":"user","content":"hi"}]}),
            Some(16),
            None,
            None,
            Some(json!(["END"])),
        ),
        (
            json!({"model":"claude-3-5-sonnet","messages":[{"role":"user","content":"hi"}]}),
            None,
            None,
            None,
            None,
        ),
    ];
    for (source, max_tokens, max_completion_tokens, top_p, stop) in cases {
        let output = translate_claude_to_openai_request(&source);
        assert_eq!(
            output.get("max_tokens").and_then(Value::as_u64),
            max_tokens.map(|value| value as u64),
            "source {source}"
        );
        assert_eq!(
            output.get("max_completion_tokens").and_then(Value::as_u64),
            max_completion_tokens.map(|value| value as u64),
            "source {source}"
        );
        assert_eq!(
            output.get("top_p").and_then(Value::as_f64),
            top_p,
            "source {source}"
        );
        if let Some(expected) = stop.as_ref().filter(|value| value.is_array()) {
            assert_eq!(output.get("stop"), Some(expected), "source {source}");
        } else {
            assert_eq!(output.get("stop"), stop.as_ref(), "source {source}");
        }
    }
}
