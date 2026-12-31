use busbar_translator::claude::{is_adaptive_thinking_unsupported, sanitize_request_for_model};
use serde_json::json;

// Go wrote 10,000 for every effort, also above the client's `max_tokens`, which Anthropic refuses.
#[test]
fn test_sanitize_claude_passthrough_haiku_adaptive_downgrade() {
    let cases = [
        (
            "claude-haiku-4-5",
            json!({"type":"adaptive"}),
            json!({"type":"enabled","budget_tokens":1024}),
            Some(json!({"display":"summarized"})),
        ),
        (
            "anthropic/claude-haiku-4.5",
            json!({"type":"adaptive"}),
            json!({"type":"enabled","budget_tokens":1024}),
            Some(json!({"display":"summarized"})),
        ),
        (
            "claude-4.5-haiku",
            json!({"type":"adaptive"}),
            json!({"type":"enabled","budget_tokens":1024}),
            Some(json!({"display":"summarized"})),
        ),
        (
            "claude-3-5-haiku-20241022",
            json!({"type":"adaptive"}),
            json!({"type":"enabled","budget_tokens":1024}),
            Some(json!({"display":"summarized"})),
        ),
        (
            "haiku",
            json!({"type":"adaptive"}),
            json!({"type":"enabled","budget_tokens":1024}),
            Some(json!({"display":"summarized"})),
        ),
        (
            "claude-haiku-5-5",
            json!({"type":"adaptive","display":"summarized"}),
            json!({"type":"adaptive","display":"summarized"}),
            Some(json!({"effort":"low","display":"summarized"})),
        ),
        (
            "claude-haiku-6",
            json!({"type":"adaptive"}),
            json!({"type":"adaptive"}),
            Some(json!({"effort":"low","display":"summarized"})),
        ),
        (
            "claude-sonnet-4-6",
            json!({"type":"adaptive"}),
            json!({"type":"adaptive"}),
            Some(json!({"effort":"low","display":"summarized"})),
        ),
        (
            "claude-haiku-4-5",
            json!({"type":"adaptive"}),
            json!({"type":"enabled","budget_tokens":1024}),
            Some(json!({"display":"summarized"})),
        ),
        (
            "claude-haiku-4-5",
            json!({"type":"enabled","budget_tokens":2048}),
            json!({"type":"enabled","budget_tokens":2048}),
            Some(json!({"display":"summarized"})),
        ),
    ];
    for (model, thinking, expected_thinking, expected_output_config) in cases {
        let body = json!({"model":model,"max_tokens":16,"thinking":thinking,
            "output_config":{"effort":"low","display":"summarized"},
            "messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]});
        let output = sanitize_request_for_model(&body, false, model);
        assert_eq!(output["thinking"], expected_thinking, "model {model}");
        assert_eq!(
            output.get("output_config"),
            expected_output_config.as_ref(),
            "model {model}"
        );
    }
}

#[test]
fn test_sanitize_claude_passthrough_haiku5_body_unchanged() {
    let body = json!({"model":"claude-haiku-5-5","max_tokens":16,
        "thinking":{"type":"adaptive"},"output_config":{"effort":"high"},
        "messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]});
    assert_eq!(
        sanitize_request_for_model(&body, false, "claude-haiku-5-5"),
        body
    );
}

#[test]
fn test_is_adaptive_thinking_unsupported() {
    for (model, expected) in [
        ("claude-haiku-4-5", true),
        ("claude-haiku-4.5", true),
        ("anthropic/claude-haiku-4.5", true),
        ("claude-4.5-haiku", true),
        ("claude-3-5-haiku-20241022", true),
        ("claude-3-haiku-20240307", true),
        ("haiku", true),
        ("HAIKU-4-5", true),
        ("claude-haiku-5-5", false),
        ("claude-haiku-5.5", false),
        ("anthropic/claude-haiku-5-5", false),
        ("claude-haiku-6", false),
        ("claude-sonnet-4-6", false),
        ("claude-sonnet-4-5-20250929", true),
        ("anthropic.claude-sonnet-4-20250514-v1:0", true),
        ("claude-opus-4.5", true),
        ("claude-opus-4-1", true),
        ("claude-3-7-sonnet-20250219", true),
        ("us.anthropic.claude-3-5-sonnet-20241022-v2:0", true),
        ("claude-opus-4-6", false),
        ("claude-opus-4.8-fast", false),
        ("claude-opus-5", false),
        ("anthropic/claude-sonnet-5.5", false),
        ("claude-opus-10", false),
        ("sonnet", false),
        ("", false),
    ] {
        assert_eq!(
            is_adaptive_thinking_unsupported(model),
            expected,
            "model {model}"
        );
    }
}
