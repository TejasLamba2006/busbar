use busbar_translator::thinking::{Intent, ProviderFamily, apply};
use serde_json::{Value, json};

fn apply_request(family: ProviderFamily, model: &str, mut body: Value) -> Value {
    body["model"] = json!(model);
    apply(&mut body, family, &Intent::Level("high".into()));
    body
}

// go: internal/thinking/format_writers_test.go::TestApplyClaudeAdaptive
#[test]
fn claude_adaptive_writer() {
    let out = apply_request(
        ProviderFamily::ClaudeAdaptive,
        "claude-opus-4.7",
        json!({"reasoning_effort":"high"}),
    );
    assert_eq!(out["output_config"], json!({"effort":"high"}));
    assert_eq!(out["thinking"], json!({"type":"adaptive"}));
    let mut body = json!({"model":"claude-fable-5-1","reasoning_effort":"high"});
    apply(
        &mut body,
        ProviderFamily::ClaudeAdaptive,
        &Intent::Level("high".into()),
    );
    assert_eq!(body["thinking"], json!({"type":"adaptive"}));
    let mut body = json!({"model":"claude-opus-4.7","thinking":{"type":"adaptive"}});
    apply(&mut body, ProviderFamily::ClaudeAdaptive, &Intent::Auto);
    assert_eq!(body["output_config"]["effort"], "high");
}

// go: internal/thinking/format_writers_test.go::TestApplyClaudeBudget
#[test]
fn claude_budget_writer() {
    let out = apply_request(
        ProviderFamily::ClaudeBudget,
        "claude-haiku-4.5",
        json!({"reasoning_effort":"high"}),
    );
    assert_eq!(out["thinking"]["type"], "enabled");
    assert_eq!(out["thinking"]["budget_tokens"], 24576);
}

// go: internal/thinking/format_writers_test.go::TestApplyOpenAI
#[test]
fn openai_writer() {
    let mut body = json!({"model":"gpt-5.3-codex"});
    apply(&mut body, ProviderFamily::OpenAi, &Intent::None);
    assert_eq!(body["reasoning_effort"], "none");
    let mut body = json!({"model":"gpt-5.3-codex"});
    apply(
        &mut body,
        ProviderFamily::OpenAi,
        &Intent::Level("max".into()),
    );
    assert_eq!(body["reasoning_effort"], "xhigh");
}

// go: internal/thinking/format_writers_test.go::TestApplyOpenAIResolvesAutoToHigh
#[test]
fn openai_auto_resolves_high() {
    let mut body = json!({"model":"gpt-5.3-codex"});
    apply(&mut body, ProviderFamily::OpenAi, &Intent::Auto);
    assert_eq!(body["reasoning_effort"], "high");
}

// go: internal/thinking/format_writers_test.go::TestApplyOpenAIResponsesOutputFloor
#[test]
fn responses_output_floor() {
    let out = apply_request(
        ProviderFamily::OpenAiResponses,
        "glm-5.3-flash-free",
        json!({"max_output_tokens":512}),
    );
    assert_eq!(out["max_output_tokens"], 25600);
}

// go: internal/thinking/format_writers_test.go::TestApplyClaudeAdaptiveOutputFloor
#[test]
fn claude_adaptive_output_floor() {
    let out = apply_request(
        ProviderFamily::ClaudeAdaptive,
        "MiniMax-M3.1-Flash-Preview",
        json!({"max_tokens":512}),
    );
    assert_eq!(out["max_tokens"], 25600);
}

// go: internal/thinking/format_responses_test.go::TestApplyOpenAIResponsesWritesNestedReasoning
#[test]
fn responses_writer_uses_nested_reasoning() {
    let mut body = json!({"reasoning_effort":"high"});
    apply(
        &mut body,
        ProviderFamily::OpenAiResponses,
        &Intent::Level("high".into()),
    );
    assert!(body.get("reasoning_effort").is_none());
    assert_eq!(body["reasoning"]["effort"], "high");
    assert_eq!(body["reasoning"]["summary"], "auto");
}

// go: internal/thinking/format_responses_test.go::TestApplyOpenAIResponsesDisableIsOmitted
#[test]
fn responses_writer_omits_disabled_reasoning() {
    let mut body = json!({"reasoning_effort":"none"});
    apply(&mut body, ProviderFamily::OpenAiResponses, &Intent::None);
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("reasoning").is_none());
}
