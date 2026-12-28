use busbar_translator::claude::{
    preserves_openrouter_anthropic_cache_control, translate_claude_to_openai_request_for,
};
use busbar_translator::shared::openai_filter::{FilterOptions, filter_openai_format};
use serde_json::{Value, json};

const MARKER_BUDGET: usize = 4;
const ANTHROPIC_MODEL: &str = "anthropic/claude-3.5-sonnet";

/// Converts a Claude body and runs the OpenAI filter the way the forward path does.
fn translate_for_test(claude: Value, provider: &str, model: &str) -> (String, Value) {
    let mut body = translate_claude_to_openai_request_for(&claude, provider, model);
    let options = FilterOptions {
        preserve_cache_control: preserves_openrouter_anthropic_cache_control(provider, model),
        ..Default::default()
    };
    let _ = filter_openai_format(&mut body, options);
    (body.to_string(), body)
}

fn ephemeral() -> Value {
    json!({"type": "ephemeral"})
}

fn claude_with_tool_marker() -> Value {
    json!({
        "model": "claude-3-5-sonnet",
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hello", "cache_control": ephemeral()}]}],
        "tools": [{"name": "lookup", "description": "look up", "input_schema": {"type": "object"}, "cache_control": ephemeral()}]
    })
}

// go: internal/translator/openrouter_cache_control_test.go::TestOpenRouterAnthropicCacheControlSurvivesConversion
#[test]
fn openrouter_anthropic_cache_control_survives_conversion() {
    let (out, body) = translate_for_test(claude_with_tool_marker(), "openrouter", ANTHROPIC_MODEL);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    let content = messages[0]["content"]
        .as_array()
        .expect("content stays a block array");
    assert_eq!(content.len(), 1);
    assert!(
        !content[0]["cache_control"].is_null(),
        "message content block lost cache_control: {out}"
    );
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert!(
        !tools[0]["cache_control"].is_null(),
        "tool lost cache_control: {out}"
    );
}

// go: internal/translator/openrouter_cache_control_test.go::TestOpenRouterAnthropicCacheControlStrippedForOtherModels
#[test]
fn openrouter_anthropic_cache_control_stripped_for_other_models() {
    for (provider, model) in [
        ("openrouter", "meta-llama/llama-3.1-70b-instruct"),
        ("alicode", ANTHROPIC_MODEL),
    ] {
        let (out, _) = translate_for_test(claude_with_tool_marker(), provider, model);
        // The filter may drop the turn entirely; either way no marker may survive.
        assert!(
            !out.contains("cache_control"),
            "cache_control survived for {provider}/{model}: {out}"
        );
    }
}

// go: internal/translator/openrouter_cache_control_test.go::TestOpenRouterAnthropicCacheControlCappedAtFour
#[test]
fn openrouter_anthropic_cache_control_capped_at_four() {
    // Six message blocks each carry a marker; the last four must survive.
    let block = |text: &str| json!({"type": "text", "text": text, "cache_control": ephemeral()});
    let claude = json!({
        "model": "claude-3-5-sonnet",
        "messages": [
            {"role": "user", "content": [block("a"), block("b"), block("c")]},
            {"role": "assistant", "content": [block("d")]},
            {"role": "user", "content": [block("e"), block("f")]}
        ]
    });
    let (out, body) = translate_for_test(claude, "openrouter", ANTHROPIC_MODEL);
    assert_eq!(out.matches("cache_control").count(), MARKER_BUDGET, "{out}");
    let survivors: Vec<&str> = body["messages"][0]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| !b["cache_control"].is_null())
        .filter_map(|b| b["text"].as_str())
        .collect();
    assert_eq!(
        survivors,
        ["c"],
        "only block c may survive in the first turn"
    );
}

// go: internal/translator/openrouter_cache_control_test.go::TestOpenRouterAnthropicCacheControlCappedToolsAndMessages
#[test]
fn openrouter_anthropic_cache_control_capped_across_tools_and_messages() {
    let tool = |name: &str| json!({"name": name, "description": "t", "input_schema": {"type": "object"}, "cache_control": ephemeral()});
    let claude = json!({
        "model": "claude-3-5-sonnet",
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi", "cache_control": ephemeral()}]}],
        "tools": [tool("a"), tool("b"), tool("c"), tool("d"), tool("e")]
    });
    let (out, _) = translate_for_test(claude, "openrouter", ANTHROPIC_MODEL);
    assert_eq!(out.matches("cache_control").count(), MARKER_BUDGET, "{out}");
}

// go: internal/translator/openrouter_claude_to_openai_cache_test.go::TestOpenRouterClaudeToOpenAISystemCacheControlSurvives
#[test]
fn openrouter_claude_system_cache_control_survives() {
    let claude = json!({
        "model": "claude-3-5-sonnet",
        "system": [{"type": "text", "text": "sys1"}, {"type": "text", "text": "sys2", "cache_control": ephemeral()}],
        "messages": [{"role": "user", "content": "hi"}]
    });
    let body = translate_claude_to_openai_request_for(&claude, "openrouter", ANTHROPIC_MODEL);
    let system = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|m| m["role"] == "system")
        .unwrap_or_else(|| panic!("no system message: {body}"));
    let content = system["content"]
        .as_array()
        .expect("system content is a block slice");
    assert!(
        content
            .iter()
            .any(|b| b["text"] == "sys2" && !b["cache_control"].is_null()),
        "system cache_control marker did not survive: {body}"
    );
}

// go: internal/translator/openrouter_claude_to_openai_cache_test.go::TestOpenRouterOpenAIFilterCapsFiveMarkers
#[test]
fn openai_filter_caps_five_markers() {
    let mut body = json!({
        "model": "x",
        "system": [{"type": "text", "text": "sys", "cache_control": ephemeral()}],
        "messages": [{"role": "user", "content": [{"type": "text", "text": "u", "cache_control": ephemeral()}]}],
        "tools": [
            {"type": "function", "function": {"name": "a"}, "cache_control": ephemeral()},
            {"type": "function", "function": {"name": "b"}, "cache_control": ephemeral()},
            {"type": "function", "function": {"name": "c"}, "cache_control": ephemeral()}
        ]
    });
    let _ = filter_openai_format(
        &mut body,
        FilterOptions {
            preserve_cache_control: true,
            ..Default::default()
        },
    );
    assert_eq!(
        body.to_string().matches("cache_control").count(),
        MARKER_BUDGET,
        "{body}"
    );
}

// go: internal/translator/openai_reasoning_alias_collision_test.go::TestOpenAIReasoningAliasCollision
#[test]
fn openai_reasoning_alias_collision() {
    let filter = |message: Value| {
        let mut body = json!({"messages": [message]});
        let changed = filter_openai_format(&mut body, FilterOptions::default());
        (changed, body["messages"][0].clone())
    };
    // string reasoning removed when reasoning_content present
    let (_, msg) = filter(
        json!({"role": "assistant", "content": "hi", "reasoning": "I am thinking", "reasoning_content": "I am thinking"}),
    );
    assert!(
        msg.get("reasoning").is_none(),
        "reasoning must be removed: {msg}"
    );
    assert_eq!(msg["reasoning_content"], "I am thinking");

    // tool call assistant message keeps reasoning_content and tool_calls
    let (_, msg) = filter(
        json!({"role": "assistant", "reasoning": "I am thinking", "reasoning_content": "I am thinking",
        "tool_calls": [{"id": "1", "type": "function"}]}),
    );
    assert!(msg.get("reasoning").is_none(), "{msg}");
    assert!(
        msg.get("reasoning_content").is_some() && msg.get("tool_calls").is_some(),
        "{msg}"
    );

    // empty-string and null reasoning_content are retained
    for empty in [json!(""), Value::Null] {
        let (_, msg) = filter(
            json!({"role": "assistant", "content": "hi", "reasoning": "I am thinking", "reasoning_content": empty}),
        );
        assert!(
            msg.get("reasoning").is_none(),
            "reasoning must be removed: {msg}"
        );
        assert!(
            msg.get("reasoning_content").is_some(),
            "{empty} reasoning_content must be kept: {msg}"
        );
    }

    // structured reasoning map preserved with reasoning_content
    let (_, msg) = filter(
        json!({"role": "assistant", "content": "hi", "reasoning": {"effort": "high"}, "reasoning_content": "I am thinking"}),
    );
    assert!(
        msg.get("reasoning").is_some() && msg.get("reasoning_content").is_some(),
        "{msg}"
    );

    // standalone reasoning preserved without reasoning_content
    let (_, msg) =
        filter(json!({"role": "assistant", "content": "hi", "reasoning": "I am thinking"}));
    assert_eq!(msg["reasoning"], "I am thinking");

    // the filter reports that it changed the body
    let mut body = json!({"messages": [{"role": "assistant", "content": "hi", "reasoning": "I am thinking", "reasoning_content": "I am thinking"}]});
    assert_eq!(
        filter_openai_format(&mut body, FilterOptions::default()),
        Ok(true)
    );
    assert!(body["messages"][0].get("reasoning").is_none());
}
