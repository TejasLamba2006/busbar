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

// Busbar 1 sets the default limit before the effort, so the effort never makes it smaller.
#[test]
fn an_effort_does_not_shrink_the_default_claude_limit() {
    let sent = |family, level: &str, model: &str, mut body: Value| {
        body["model"] = json!(model);
        apply(&mut body, family, &Intent::Level(level.into()));
        (body["max_tokens"].as_i64(), body["thinking"]["budget_tokens"].as_i64())
    };
    use ProviderFamily::{ClaudeAdaptive, ClaudeBudget, OpenAi};
    for level in ["low", "high", "max"] {
        assert_eq!(sent(ClaudeAdaptive, level, "claude-opus-5-5", json!({})).0, Some(64_000), "{level}");
    }
    assert_eq!(sent(ClaudeBudget, "low", "claude-haiku-4-5", json!({})), (Some(64_000), Some(1_024)));
    assert_eq!(sent(ClaudeBudget, "max", "claude-haiku-4-5", json!({})), (Some(64_000), Some(62_976)));
    assert_eq!(sent(ClaudeBudget, "max", "claude-opus-4-1", json!({})), (Some(32_000), Some(30_976)));
    // On OpenAI's format no limit is written: the provider's own default counts.
    assert_eq!(sent(OpenAi, "low", "claude-opus-5-5", json!({})).0, None);
    // A limit of the client is still raised above the budget, as before.
    for family in [ClaudeAdaptive, ClaudeBudget, OpenAi] {
        assert_eq!(sent(family, "high", "claude-haiku-4-5", json!({"max_tokens":512})).0, Some(25_600));
    }
}

// Busbar 1 writes no limit for an effort. The provider's own default is the model's limit.
#[test]
fn an_effort_writes_no_limit_for_gpt_and_command_code() {
    use ProviderFamily::{ClaudeBudget, OpenAi, OpenAiResponses};
    let limit = |family, provider: &str, model: &str, own: Value| {
        let mut body = json!({"model":model,"thinking_provider":provider,"max_tokens":own});
        apply(&mut body, family, &Intent::Level("low".into()));
        body.get("max_output_tokens").or(body.get("max_tokens")).and_then(Value::as_i64)
    };
    for family in [OpenAi, OpenAiResponses, ClaudeBudget] {
        for (provider, model) in [
            ("openai", "gpt-6-luna"),
            ("openai", "gpt-5.3-codex"),
            ("openai", "o3"),
            ("openrouter", "openai/gpt-6-luna"),
            ("commandcode-goat", "deepseek/deepseek-v4-pro"),
        ] {
            assert_eq!(limit(family, provider, model, json!(null)), None, "{provider}/{model}");
            assert_eq!(limit(family, provider, model, json!(900)), Some(2_048), "{provider}/{model}");
            assert_eq!(limit(family, provider, model, json!(9_000)), Some(9_000), "{provider}/{model}");
        }
    }
    for family in [OpenAi, OpenAiResponses] {
        for (provider, model) in [("anthropic", "claude-opus-5-5"), ("xai", "grok-4.7"), ("glm", "glm-5.3")] {
            assert_eq!(limit(family, provider, model, json!(null)), None, "{provider}/{model}");
            assert_eq!(limit(family, provider, model, json!(900)), Some(2_048), "{provider}/{model}");
        }
    }
    // Claude on Command Code in Claude's format keeps a limit, which that format requires.
    assert_eq!(limit(ClaudeBudget, "commandcode", "claude-haiku-4-5", json!(null)), Some(64_000));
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
