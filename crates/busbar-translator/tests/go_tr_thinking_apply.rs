#![allow(clippy::type_complexity)]
//! Go `internal/thinking` ports that run the full capability-driven pass.

use busbar_translator::thinking::{
    EFFORT_LEVELS, Intent, PROVIDER_THINKING_MODES, Suffix, apply_for_model, apply_json,
    body_mentions_thinking, body_model_has_suffix, capture_thinking, clamp_disable_to_minimal,
    gemini_config, normalize_provider_mode, normalize_thinking_config, openai_thinking_display,
    parse_suffix, strip, strip_suffix,
};
use serde_json::{Value, json};

fn run(target: &str, provider: &str, model: &str, body: Value, over: Option<Intent>) -> Value {
    let mut body = body;
    apply_for_model(&mut body, target, provider, model, over.as_ref());
    body
}

fn json_of(raw: &str) -> Value {
    serde_json::from_str(raw).expect("fixture json")
}

fn absent(body: &Value, keys: &[&str]) {
    for key in keys {
        assert!(body.get(key).is_none(), "unexpected {key} in {body}");
    }
}

// go: internal/thinking/format_test.go::TestMuseSparkContributorClamp
#[test]
fn muse_spark_contributor_cannot_disable() {
    const M: &str = "muse-spark-1.3-contributor";
    let cases = [
        (
            "effort-none",
            M.to_owned(),
            json!({"model": M, "reasoning_effort": "none"}),
            None,
        ),
        (
            "thinking-disabled",
            M.to_owned(),
            json!({"model": M, "thinking": {"type": "disabled"}}),
            None,
        ),
        (
            "none-suffix",
            format!("{M}(none)"),
            json!({"model": M}),
            None,
        ),
        (
            "override-off",
            M.to_owned(),
            json!({"model": M}),
            Some(Intent::None),
        ),
    ];
    for (name, model, body, over) in cases {
        let out = run("openai", "cline", &model, body, over);
        assert_eq!(out["reasoning_effort"], "minimal", "{name}: {out}");
    }
}

// go: internal/thinking/format_test.go::TestApplyReasoningEnabledFalseEqualsEffortNone
#[test]
fn reasoning_enabled_false_equals_effort_none() {
    let cases = [
        ("openai", "openai", "openai", "gpt-5.3-codex"),
        (
            "openai-responses",
            "openai-responses",
            "muse",
            "muse-spark-1.3-contributor",
        ),
        ("claude-adaptive", "claude", "claude", "claude-opus-4.7"),
        ("claude-budget", "claude", "claude", "claude-haiku-4.5"),
        ("gemini-level", "openai", "gemini", "gemini-3-pro"),
        ("gemini-budget", "openai", "gemini", "gemini-2.5-pro"),
        ("zai", "openai", "glm", "glm-4.6"),
        ("qwen", "openai", "qwen", "qwen3-max"),
        ("deepseek", "openai", "deepseek", "deepseek-v4-pro"),
        ("kimi", "openai", "kimi", "kimi-k2.6"),
        ("minimax", "claude", "minimax", "MiniMax-M3"),
        ("hunyuan", "openai", "hunyuan", "hunyuan-turbos"),
        ("step", "openai", "deepseek", "step-5-preview"),
        ("tokenrouter", "openai", "tokenrouter", "step-5-preview"),
        ("kiro", "openai", "kiro", "claude-sonnet-4.6"),
        (
            "commandcode",
            "commandcode",
            "commandcode",
            "deepseek-v4-pro",
        ),
    ];
    for (name, target, provider, model) in cases {
        let enabled = run(
            target,
            provider,
            model,
            json!({"model": model, "reasoning": {"enabled": false}}),
            None,
        );
        let none = run(
            target,
            provider,
            model,
            json!({"model": model, "reasoning_effort": "none"}),
            None,
        );
        assert_eq!(enabled, none, "{name}");
    }
}

// go: internal/thinking/format_test.go::TestApplyJSONLeavesABodyWithoutIntentByteIdentical
#[test]
fn apply_json_leaves_a_body_without_intent_byte_identical() {
    let body =
        br#"{"model":"m","user_id":9007199254740993,"messages":[{"role":"user","content":"hi"}]}"#;
    assert_eq!(&*apply_json(body, "openai", "openai", "m", None), body);
}

// go: internal/thinking/format_test.go::TestApplyReportsWhetherItChangedTheBody
#[test]
fn apply_reports_whether_it_changed_the_body() {
    let mut plain = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
    assert!(!apply_for_model(&mut plain, "openai", "openai", "m", None));
    let mut with_effort = json!({"model": "m", "reasoning_effort": "high", "messages": [{"role": "user", "content": "hi"}]});
    assert!(apply_for_model(
        &mut with_effort,
        "openai",
        "openai",
        "m",
        None
    ));
}

// go: internal/thinking/format_test.go::TestResolveFormatPrefersTheWireOverTheProviderRegistry
#[test]
fn responses_wire_beats_the_provider_registry() {
    let out = run(
        "openai-responses",
        "openrouter",
        "openai/gpt-5.4",
        json!({"model": "openai/gpt-5.4", "reasoning_effort": "high"}),
        None,
    );
    assert_eq!(out["reasoning"]["effort"], "high", "{out}");
    absent(&out, &["reasoning_effort"]);
}

// go: internal/thinking/format_test.go::TestResolveFormatUsesTheProviderRegistryOffTheResponsesWire
#[test]
fn registry_decides_off_the_responses_wire() {
    let out = run(
        "openai",
        "openrouter",
        "openai/gpt-5.4",
        json!({"model": "openai/gpt-5.4", "reasoning_effort": "high"}),
        None,
    );
    assert_eq!(out["reasoning_effort"], "high", "{out}");
}

// go: internal/thinking/format_test.go::TestOpenAIWireResolvesAutoToHigh
#[test]
fn openai_wire_resolves_auto_to_high() {
    let m = "openai/gpt-5.4";
    for (name, body, want) in [
        (
            "effort auto",
            json!({"model": m, "reasoning_effort": "auto"}),
            "high",
        ),
        (
            "adaptive",
            json!({"model": m, "thinking": {"type": "adaptive"}}),
            "high",
        ),
        ("low", json!({"model": m, "reasoning_effort": "low"}), "low"),
        (
            "medium",
            json!({"model": m, "reasoning_effort": "medium"}),
            "medium",
        ),
        (
            "high",
            json!({"model": m, "reasoning_effort": "high"}),
            "high",
        ),
        (
            "none",
            json!({"model": m, "reasoning_effort": "none"}),
            "none",
        ),
    ] {
        let out = run("openai", "openrouter", m, body, None);
        assert_eq!(out["reasoning_effort"], want, "{name}: {out}");
    }
}

// go: internal/thinking/format_test.go::TestApplyStepOmitsDisable
#[test]
fn step_omits_disable() {
    let out = run(
        "openai",
        "cline",
        "step-5-preview",
        json!({"model": "step-5-preview", "reasoning_effort": "none"}),
        None,
    );
    absent(&out, &["reasoning_effort", "thinking", "enable_thinking"]);
}

// go: internal/thinking/format_test.go::TestApplyStepClampsMaxToHigh
#[test]
fn step_clamps_max_to_high() {
    for level in ["max", "xhigh"] {
        let out = run(
            "openai",
            "deepseek",
            "step-5-preview",
            json!({"reasoning_effort": level}),
            None,
        );
        assert_eq!(out["reasoning_effort"], "high", "{level}: {out}");
    }
    let out = run(
        "openai",
        "deepseek",
        "step-5-preview",
        json!({"reasoning_effort": "medium"}),
        None,
    );
    assert_eq!(out["reasoning_effort"], "medium");
}

// go: internal/thinking/format_test.go::TestApplyRewritesSuffixedModel
#[test]
fn suffixed_model_is_rewritten() {
    let out = run(
        "openai",
        "deepseek",
        "deepseek-v4-pro(high)",
        json!({"model": "deepseek-v4-pro(high)", "messages": []}),
        None,
    );
    assert_eq!(out["model"], "deepseek-v4-pro");
    assert_eq!(out["reasoning_effort"], "high", "{out}");
    let out = run(
        "openai",
        "deepseek",
        "step-5-preview(none)",
        json!({"model": "step-5-preview(none)", "reasoning_effort": "high"}),
        None,
    );
    assert_eq!(out["model"], "step-5-preview");
    absent(&out, &["reasoning_effort"]);
}

// go: internal/thinking/format_test.go::TestApplyGuards
#[test]
fn apply_guards() {
    let out = run(
        "openai",
        "openai",
        "gpt-4o",
        json!({"reasoning_effort": "high", "thinking": {"type": "enabled"}}),
        None,
    );
    absent(&out, &["reasoning_effort", "thinking"]);
    let input = json!({"model": "step-5-preview", "messages": []});
    assert_eq!(
        run("openai", "deepseek", "step-5-preview", input.clone(), None),
        input
    );
    let out = run(
        "openai",
        "qwen",
        "qwq-32b",
        json!({"reasoning_effort": "none"}),
        None,
    );
    assert_eq!(out["enable_thinking"], true, "{out}");
    assert_eq!(
        busbar_providers::caps::get_capabilities_for_model("cline", "step-5-preview").thinking_format,
        "step"
    );
}

// go: internal/thinking/format_test.go::TestApplyJSON
#[test]
fn apply_json_scenarios() {
    let out = apply_json(
        br#"{"model":"step-5-preview","reasoning_effort":"none"}"#,
        "openai",
        "cline",
        "step-5-preview",
        None,
    );
    assert!(!String::from_utf8_lossy(&out).contains("reasoning_effort"));
    let plain = br#"{"model":"m","messages":[]}"#;
    assert_eq!(&*apply_json(plain, "openai", "openai", "m", None), plain);
    let suffixed = br#"{"model":"step-5-preview(none)","messages":[]}"#;
    assert!(
        !String::from_utf8_lossy(&apply_json(
            suffixed,
            "openai",
            "deepseek",
            "step-5-preview",
            None
        ))
        .contains("(none)")
    );
    let bad = b"{nope";
    assert_eq!(&*apply_json(bad, "openai", "openai", "m(none)", None), bad);
    let once = apply_json(
        br#"{"model":"m","reasoning_effort":"high"}"#,
        "openai",
        "openai",
        "gpt-5",
        None,
    )
    .into_owned();
    let twice = apply_json(&once, "openai", "openai", "gpt-5", None);
    assert_eq!(
        serde_json::from_slice::<Value>(&once).unwrap(),
        serde_json::from_slice::<Value>(&twice).unwrap()
    );
}

// go: internal/thinking/determinism_test.go::TestApplyJSONDeterministic
#[test]
fn apply_json_is_deterministic() {
    let input = br#"{"model":"m","reasoning_effort":"high","messages":[]}"#;
    let first = apply_json(input, "openai", "openai", "gpt-5", None).into_owned();
    for _ in 0..50 {
        assert_eq!(
            &*apply_json(input, "openai", "openai", "gpt-5", None),
            &first[..]
        );
    }
}

// go: internal/thinking/format_responses_test.go::TestApplyOpenAIResponsesWritesNestedReasoning
#[test]
fn responses_target_writes_nested_reasoning() {
    for (provider, model) in [
        ("opencode", "muse-spark-1.3-contributor-free"),
        ("muse", "muse-spark-1.3-contributor"),
    ] {
        let out = run(
            "openai-responses",
            provider,
            model,
            json!({"reasoning_effort": "high"}),
            None,
        );
        absent(&out, &["reasoning_effort"]);
        assert_eq!(out["reasoning"]["effort"], "high", "{out}");
        if provider == "opencode" {
            assert_eq!(out["reasoning"]["summary"], "auto");
        }
    }
}

// go: internal/thinking/format_responses_test.go::TestApplyOpenAIResponsesDisableIsOmitted
#[test]
fn responses_disable_is_omitted() {
    let out = run(
        "openai-responses",
        "opencode",
        "gpt-5.3-codex",
        json!({"reasoning_effort": "none"}),
        None,
    );
    absent(&out, &["reasoning_effort", "reasoning"]);
}

// go: internal/thinking/format_writers_test.go::TestApplyClaudeAdaptiveDisplayPreserved
#[test]
fn claude_adaptive_display_is_preserved_for_always_on_claude() {
    let out = run(
        "claude",
        "github",
        "claude-opus-5.5",
        json!({"thinking": {"type": "adaptive", "display": "summarized"}, "output_config": {"effort": "high"}}),
        None,
    );
    assert_eq!(
        out["thinking"],
        json!({"type": "adaptive", "display": "summarized"}),
        "{out}"
    );
    assert_eq!(out["output_config"], json!({"effort": "high"}));
    let out = run(
        "claude",
        "github",
        "claude-opus-5.5",
        json!({"thinking": {"type": "disabled"}}),
        None,
    );
    absent(&out, &["thinking"]);
    assert_eq!(out["output_config"], json!({"effort": "low"}), "{out}");
    let out = run(
        "claude",
        "minimax-code",
        "MiniMax-M3.1-Flash-Preview",
        json!({"thinking": {"type": "adaptive", "display": "summarized"}, "output_config": {"effort": "high"}}),
        None,
    );
    absent(&out, &["thinking"]);
    assert_eq!(out["output_config"], json!({"effort": "high"}));
}

// go: internal/thinking/format_writers_test.go::TestEnsureClaudeOutputFloorCapped
#[test]
fn output_floor_is_capped_at_the_model_limit() {
    // The cap is the model's own output limit; the writer reads it from the capability hints.
    let mut body =
        json!({"model": "claude-haiku-4.5", "max_tokens": 512, "thinking_max_output": 4000});
    busbar_translator::thinking::apply(
        &mut body,
        busbar_translator::thinking::ProviderFamily::ClaudeAdaptive,
        &Intent::Level("high".into()),
    );
    assert_eq!(body["max_tokens"], 4000);
    absent(&body, &["max_completion_tokens"]);
}

// go: internal/thinking/format_writers_test.go::TestApplyOpenAIOutputFloor
#[test]
fn openai_output_floor() {
    let out = run(
        "openai",
        "glm",
        "glm-5.3-flash-free",
        json!({"reasoning_effort": "high", "max_completion_tokens": 512}),
        None,
    );
    assert_eq!(out["max_completion_tokens"], 25600, "{out}");
    absent(&out, &["max_tokens"]);
    let out = run(
        "openai",
        "glm",
        "glm-5.3-flash-free",
        json!({"reasoning_effort": "low", "max_completion_tokens": 8000}),
        None,
    );
    assert_eq!(out["max_completion_tokens"], 8000);
    let out = run(
        "openai",
        "openai",
        "gpt-5.3-codex",
        json!({"reasoning_effort": "none", "max_tokens": 512}),
        None,
    );
    assert_eq!(out["max_tokens"], 512);
    let out = run(
        "openai",
        "glm",
        "glm-5.3-flash-free",
        json!({"reasoning_effort": "high"}),
        None,
    );
    // Go writes 25600 here; Busbar 1 writes no limit when the client sets none.
    absent(&out, &["max_tokens", "max_completion_tokens"]);
}

// go: internal/thinking/format_writers_test.go::TestApplyZai
#[test]
fn zai_writer() {
    let out = run(
        "openai",
        "glm",
        "glm-4.6",
        json!({"reasoning_effort": "none"}),
        None,
    );
    assert_eq!(out["enable_thinking"], false, "{out}");
    absent(&out, &["thinking"]);
    for (input, want) in [
        ("high", "high"),
        ("max", "max"),
        ("xhigh", "max"),
        ("low", "low"),
        ("medium", "high"),
        ("minimal", "low"),
    ] {
        let out = run(
            "openai",
            "glm-cn",
            "glm-5.3",
            json!({"reasoning_effort": input}),
            None,
        );
        assert_eq!(
            out["thinking"],
            json!({"type": "enabled"}),
            "{input}: {out}"
        );
        assert_eq!(out["reasoning_effort"], want, "{input}: {out}");
    }
    let out = run(
        "openai",
        "glm-cn",
        "glm-4.7",
        json!({"reasoning_effort": "low"}),
        None,
    );
    absent(&out, &["reasoning_effort"]);
}

// go: internal/thinking/format_writers_test.go::TestApplyQwenDeepseekKimiMinimaxHunyuan
#[test]
fn qwen_deepseek_kimi_minimax_hunyuan_writers() {
    let out = run(
        "openai",
        "qwen",
        "qwen3-max",
        json!({"reasoning_effort": "medium"}),
        None,
    );
    assert_eq!(out["enable_thinking"], true);
    assert_eq!(out["thinking_budget"], 8192);
    let out = run(
        "openai",
        "qwen",
        "qwq-32b",
        json!({"reasoning_effort": "none"}),
        None,
    );
    assert_eq!(out["enable_thinking"], true);
    let out = run(
        "openai",
        "deepseek",
        "deepseek-v4-pro",
        json!({"reasoning_effort": "low"}),
        None,
    );
    assert_eq!(out["thinking"], json!({"type": "enabled"}));
    assert_eq!(out["reasoning_effort"], "high");
    let out = run(
        "openai",
        "openai-compatible-sglang",
        "deepseek-v4-pro",
        json!({"thinking": {"type": "enabled", "budget_tokens": 4096.0}}),
        None,
    );
    assert_eq!(
        out["thinking"],
        json!({"type": "enabled", "budget_tokens": 4096}),
        "{out}"
    );
    let out = run(
        "openai",
        "deepseek",
        "deepseek-v4-pro",
        json!({"thinking": {"type": "enabled", "budget_tokens": 4096.0}}),
        None,
    );
    assert_eq!(out["thinking"], json!({"type": "enabled"}));
    let out = run(
        "openai",
        "kimi",
        "kimi-k2.6",
        json!({"reasoning_effort": "high"}),
        None,
    );
    assert_eq!(out["reasoning_effort"], "high");
    let out = run(
        "openai",
        "kimchi",
        "kimi-k2.7",
        json!({"reasoning_effort": "auto"}),
        None,
    );
    assert_eq!(out["reasoning_effort"], "high");
    let out = run(
        "openai",
        "kimchi",
        "kimi-k2.7",
        json!({"reasoning_effort": "minimal"}),
        None,
    );
    assert_eq!(out["reasoning_effort"], "low");
    let out = run(
        "claude",
        "minimax",
        "MiniMax-M3",
        json!({"reasoning_effort": "high"}),
        None,
    );
    assert_eq!(out["thinking"], json!({"type": "adaptive"}));
    let out = run(
        "openai",
        "hunyuan",
        "hunyuan-turbos",
        json!({"reasoning_effort": "medium"}),
        None,
    );
    assert_eq!(
        out["thinking"],
        json!({"type": "enabled", "budget_tokens": 8192})
    );
}

// go: internal/thinking/format_writers_test.go::TestApplyTokenRouter
#[test]
fn tokenrouter_writer() {
    for body in [
        json!({"reasoning_effort": "none"}),
        json!({"reasoning_effort": "auto"}),
    ] {
        let out = run("openai", "tokenrouter", "step-5-preview", body, None);
        absent(&out, &["reasoning_effort"]);
    }
    let out = run(
        "openai",
        "tokenrouter",
        "step-5-preview",
        json!({"reasoning_effort": "max"}),
        None,
    );
    assert_eq!(out["reasoning_effort"], "max");
}

// go: internal/thinking/format_writers_test.go::TestApplyTokenRouterClampsDisableOnAModelThatCannotDisable
#[test]
fn tokenrouter_clamps_disable_to_the_enum_floor() {
    let out = run(
        "openai",
        "tokenrouter",
        "z-ai/glm-5.3-free",
        json!({"reasoning_effort": "none"}),
        None,
    );
    assert_eq!(out["reasoning_effort"], "low", "{out}");
}

// go: internal/thinking/format_writers_test.go::TestApplyClaudeBudgetStaysAboveTheApiFloor
#[test]
fn claude_budget_stays_above_the_api_floor() {
    let out = run(
        "claude",
        "claude",
        "claude-haiku-4.5",
        json!({"reasoning_effort": "minimal"}),
        None,
    );
    assert_eq!(out["thinking"]["type"], "enabled");
    assert_eq!(out["thinking"]["budget_tokens"], 1024);
}

// go: internal/thinking/format_writers_test.go::TestApplyCommandcodeThroughTheCapabilityOverlay
#[test]
fn commandcode_through_the_capability_overlay() {
    let out = run(
        "openai",
        "commandcode",
        "deepseek/deepseek-v4-pro",
        json!({"model": "deepseek/deepseek-v4-pro", "reasoning_effort": "max"}),
        None,
    );
    assert_eq!(out["reasoning_effort"], "max", "{out}");
}

// go: internal/thinking/format_writers_test.go::TestApplyCommandcode
#[test]
fn commandcode_writes_into_params_or_flat() {
    let out = run(
        "commandcode",
        "commandcode",
        "deepseek/deepseek-v4.1-flash",
        json!({"params": {"model": "deepseek/deepseek-v4.1-flash"}, "reasoning_effort": "high"}),
        None,
    );
    assert_eq!(out["params"]["reasoning_effort"], "high", "{out}");
    absent(&out, &["reasoning_effort", "thinking"]);
    let out = run(
        "commandcode",
        "commandcode",
        "deepseek-v4-pro",
        json!({"reasoning_effort": "max"}),
        None,
    );
    assert_eq!(out["reasoning_effort"], "max");
}

// go: internal/thinking/format_writers_test.go::TestApplyDisplay
#[test]
fn claude_budget_keeps_the_requested_display() {
    let out = run(
        "claude",
        "claude",
        "claude-haiku-4.5",
        json!({"thinking": {"type": "enabled", "budget_tokens": 4096.0, "display": "summarized"}, "reasoning_effort": "high"}),
        None,
    );
    assert_eq!(out["thinking"]["display"], "summarized", "{out}");
}

// go: internal/thinking/format_writers_test.go::TestApplyZaiPorted
#[test]
fn zai_ported_expectations() {
    let cases = [
        (
            "glm-5.3",
            r#"{"model":"glm-5.3","reasoning_effort":"none"}"#,
            json!({"reasoning_effort": "low", "thinking": {"type": "enabled"}}),
        ),
        (
            "glm-5.3-flash",
            r#"{"model":"glm-5.3-flash","reasoning_effort":"none"}"#,
            json!({"thinking": {"type": "enabled"}}),
        ),
        (
            "glm-5.2",
            r#"{"model":"glm-5.2","reasoning_effort":"none"}"#,
            json!({"reasoning_effort": "low", "thinking": {"type": "enabled"}}),
        ),
        (
            "glm-4.6v",
            r#"{"model":"glm-4.6v","reasoning_effort":"none"}"#,
            json!({"enable_thinking": false}),
        ),
        (
            "glm-4.6v",
            r#"{"model":"glm-4.6v","reasoning_effort":"off"}"#,
            json!({"enable_thinking": false}),
        ),
        (
            "glm-5.3",
            r#"{"model":"glm-5.3","reasoning_effort":"medium"}"#,
            json!({"reasoning_effort": "high", "thinking": {"type": "enabled"}}),
        ),
        (
            "glm-5.3",
            r#"{"model":"glm-5.3","reasoning_effort":"xhigh"}"#,
            json!({"reasoning_effort": "max", "thinking": {"type": "enabled"}}),
        ),
        (
            "glm-4.6v",
            r#"{"model":"glm-4.6v","reasoning_effort":"high"}"#,
            json!({"thinking": {"type": "enabled"}}),
        ),
        (
            "glm-4.6v",
            r#"{"model":"glm-4.6v","thinking":{"type":"disabled"}}"#,
            json!({"enable_thinking": false}),
        ),
        (
            "glm-5.3",
            r#"{"model":"glm-5.3","reasoning":{"effort":"high"}}"#,
            json!({"reasoning_effort": "high", "thinking": {"type": "enabled"}}),
        ),
        (
            "glm-5.3",
            r#"{"model":"glm-5.3","output_config":{"effort":"low"},"reasoning_effort":"high"}"#,
            json!({"reasoning_effort": "low", "thinking": {"type": "enabled"}}),
        ),
        (
            "gpt-4o",
            r#"{"model":"gpt-4o","reasoning_effort":"high"}"#,
            json!({}),
        ),
    ];
    for (model, input, want) in cases {
        let out = run("openai", "", model, json_of(input), None);
        for key in [
            "thinking",
            "reasoning_effort",
            "enable_thinking",
            "reasoning",
        ] {
            assert_eq!(
                out.get(key).unwrap_or(&Value::Null),
                want.get(key).unwrap_or(&Value::Null),
                "{model} {input} {key}: {out}"
            );
        }
    }
}

// go: internal/thinking/kiro_writer_test.go::TestKiroEffortBudget
#[test]
fn kiro_effort_becomes_a_concrete_budget() {
    let ceiling = 32000;
    let cases: [(&str, Value, &str, i64); 13] = [
        (
            "minimal",
            json!({"reasoning_effort": "minimal"}),
            "claude-opus-5",
            512,
        ),
        (
            "low",
            json!({"reasoning_effort": "low"}),
            "claude-opus-5",
            1024,
        ),
        (
            "medium",
            json!({"reasoning_effort": "medium"}),
            "claude-opus-5",
            8192,
        ),
        (
            "high",
            json!({"reasoning_effort": "high"}),
            "claude-opus-5",
            24576,
        ),
        (
            "xhigh",
            json!({"reasoning_effort": "xhigh"}),
            "claude-opus-5",
            ceiling,
        ),
        (
            "max",
            json!({"reasoning_effort": "max"}),
            "claude-opus-5",
            ceiling,
        ),
        (
            "responses",
            json!({"reasoning": {"effort": "high"}}),
            "claude-opus-5",
            24576,
        ),
        (
            "explicit",
            json!({"thinking": {"type": "enabled", "budget_tokens": 2048.0}}),
            "claude-opus-5",
            2048,
        ),
        (
            "future id",
            json!({"reasoning_effort": "high"}),
            "claude-sonnet-4.60",
            24576,
        ),
        ("no effort", json!({"messages": []}), "claude-opus-5", 0),
        (
            "disabled",
            json!({"reasoning_effort": "none"}),
            "claude-opus-5",
            0,
        ),
        (
            "legacy 4.5",
            json!({"reasoning_effort": "high"}),
            "claude-opus-4.5",
            0,
        ),
        ("gpt", json!({"reasoning_effort": "high"}), "gpt-5.6-sol", 0),
    ];
    for (name, body, model, budget) in cases {
        let out = run("openai", "kiro", model, body, None);
        let fields = out.get("additionalModelRequestFields");
        if budget == 0 {
            assert!(fields.is_none(), "{name}: {out}");
            continue;
        }
        let thinking =
            &fields.unwrap_or_else(|| panic!("{name}: missing fields in {out}"))["thinking"];
        assert_eq!(thinking["type"], "enabled", "{name}");
        assert_eq!(thinking["budget_tokens"], budget, "{name}");
    }
}

// go: internal/thinking/openai_compat_max_effort_test.go::TestOpenAICompatMaxEffort
#[test]
fn openai_compat_nodes_keep_max_effort() {
    let cases = [
        (
            "compat reasoning_effort max",
            "openai-compatible-chat-test",
            "gpt-6-astra",
            json!({"model": "gpt-6-astra", "reasoning_effort": "max"}),
            "max",
        ),
        (
            "compat output_config",
            "openai-compatible-chat-test",
            "gpt-6-astra",
            json!({"model": "gpt-6-astra", "output_config": {"effort": "max"}}),
            "max",
        ),
        (
            "compat gpt-5",
            "openai-compatible-chat-test",
            "gpt-5",
            json!({"model": "gpt-5", "reasoning_effort": "max"}),
            "xhigh",
        ),
        (
            "built-in openai",
            "openai",
            "gpt-6-astra",
            json!({"model": "gpt-6-astra", "reasoning_effort": "max"}),
            "xhigh",
        ),
    ];
    for (name, provider, model, body, want) in cases {
        let out = run("openai", provider, model, body.clone(), None);
        assert_eq!(out["reasoning_effort"], want, "{name} Apply: {out}");
        let raw = serde_json::to_vec(&body).unwrap();
        let out: Value =
            serde_json::from_slice(&apply_json(&raw, "openai", provider, model, None)).unwrap();
        assert_eq!(out["reasoning_effort"], want, "{name} ApplyJSON: {out}");
    }
}

// go: internal/thinking/gemini_omni_wire_test.go::TestGeminiOmniWireLevel
#[test]
fn gemini_omni_pins_every_level_to_high() {
    let provider = "openai-compatible-chat-studio";
    let model = "studio/gemini-omni-1.2-flash";
    let wire = |target: &str, level: &str, pointer: &str| -> Value {
        let body = format!(
            r#"{{"model":"{model}","reasoning_effort":"{level}","messages":[{{"role":"user","content":"hi"}}]}}"#
        );
        let out: Value =
            serde_json::from_slice(&apply_json(body.as_bytes(), target, provider, model, None))
                .unwrap();
        out.pointer(pointer).cloned().unwrap_or(Value::Null)
    };
    for level in ["medium", "minimal", "low", "high", "none", "xhigh"] {
        assert_eq!(
            wire("openai", level, "/reasoning_effort"),
            "high",
            "openai {level}"
        );
        assert_eq!(
            wire("openai-responses", level, "/reasoning_effort"),
            "high",
            "responses {level}"
        );
        assert_eq!(
            wire(
                "gemini",
                level,
                "/generationConfig/thinkingConfig/thinkingLevel"
            ),
            "high",
            "gemini {level}"
        );
    }
    assert_eq!(wire("openai", "max", "/reasoning_effort"), "xhigh");
    let body = format!(r#"{{"model":"{model}","messages":[{{"role":"user","content":"hi"}}]}}"#);
    assert_eq!(
        &*apply_json(body.as_bytes(), "openai", provider, model, None),
        body.as_bytes()
    );
}

// go: internal/thinking/modes_test.go::TestNormalizeProviderThinkingMode
#[test]
fn provider_thinking_mode_normalization() {
    for (mode, want) in [
        ("auto", Some("auto")),
        ("on", Some("on")),
        ("off", Some("off")),
        ("minimal", Some("minimal")),
        ("low", Some("low")),
        ("medium", Some("medium")),
        ("high", Some("high")),
        ("xhigh", Some("xhigh")),
        ("max", Some("max")),
        ("HIGH", Some("high")),
        ("  off  ", Some("off")),
        ("none", Some("none")),
        ("banana", None),
        ("ultra", None),
        ("", None),
        ("   ", None),
    ] {
        assert_eq!(normalize_provider_mode(mode).as_deref(), want, "{mode:?}");
    }
}

// go: internal/thinking/modes_test.go::TestProviderThinkingModesCoverTheLevelVocabulary
#[test]
fn provider_modes_cover_every_effort_level() {
    for level in EFFORT_LEVELS {
        assert!(PROVIDER_THINKING_MODES.contains(&level), "{level}");
    }
}

// go: internal/thinking/scan_test.go::TestBodyMentionsThinkingIgnoresContent
#[test]
fn body_scan_matches_keys_not_words() {
    let body =
        br#"{"model":"m","messages":[{"role":"user","content":"explain \"reasoning\" please"}]}"#;
    assert!(!body_mentions_thinking(body));
    assert!(body_mentions_thinking(
        br#"{"model":"m","reasoning_effort":"high"}"#
    ));
    assert!(body_mentions_thinking(
        br#"{"model":"m","thinking":{"type":"enabled"}}"#
    ));
}

// go: internal/thinking/scan_test.go::TestBodyModelHasSuffixStaysFastOnALargeBody
#[test]
fn model_suffix_scan_is_linear_on_a_large_body() {
    let body = format!(
        r#"{{"data":[{}]}}"#,
        vec![r#"{"model":123}"#; 80_000].join(",")
    );
    assert!(body.len() > 1 << 20);
    let start = std::time::Instant::now();
    assert!(!body_model_has_suffix(body.as_bytes()));
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "scan is not linear"
    );
}

// go: internal/thinking/scan_test.go::TestBodyModelHasSuffixFindsTheSuffix
#[test]
fn model_suffix_scan_finds_the_suffix() {
    for (body, want) in [
        (r#"{"model":"m(high)"}"#, true),
        (r#"{"model" : "m(high)"}"#, true),
        (r#"{"model":"m"}"#, false),
        (r#"{"modelId":"m(high)"}"#, true),
        (r#"{"model_id":"m(high)"}"#, true),
        (r#"{"note":"see (docs)"}"#, false),
        (r#"{"x":"model","model":"m"}"#, false),
        (r#"{"model":"m(high"#, false),
    ] {
        assert_eq!(body_model_has_suffix(body.as_bytes()), want, "{body}");
    }
}

// go: internal/thinking/intent_test.go::TestCaptureThinking
#[test]
fn capture_thinking_adds_the_display_ask() {
    let got = capture_thinking(&json!({"reasoning_effort": "high"})).unwrap();
    assert_eq!(
        (got.intent, got.display),
        (Intent::Level("high".into()), "summarized")
    );
    let got =
        capture_thinking(&json!({"reasoning": {"effort": "high", "summary": "detailed"}})).unwrap();
    assert_eq!(got.display, "summarized");
    let got =
        capture_thinking(&json!({"reasoning": {"effort": "high", "summary": "none"}})).unwrap();
    assert_eq!(got.display, "");
    let got = capture_thinking(&json!({"reasoning_effort": "none"})).unwrap();
    assert_eq!((got.intent, got.display), (Intent::None, ""));
    assert!(capture_thinking(&json!({"model": "x"})).is_none());
}

// go: internal/thinking/intent_test.go::TestNumberFieldRejectsOutOfRange
#[test]
fn out_of_range_budgets_are_not_budgets() {
    use busbar_translator::thinking::extract;
    assert_eq!(
        extract(&json!({"thinking": {"type": "enabled", "budget_tokens": 1e30}})),
        Some(Intent::Auto)
    );
    assert_eq!(
        extract(&json!({"thinking": {"type": "enabled", "budget_tokens": "not a number"}})),
        Some(Intent::Auto)
    );
    assert_eq!(
        extract(&json!({"thinking": {"type": "enabled", "budget_tokens": 1024.0}})),
        Some(Intent::Budget(1024))
    );
}

// go: internal/thinking/intent_test.go::TestParseSuffixRejectsAnOverflowingBudget
#[test]
fn overflowing_suffix_budget_still_strips_the_model() {
    assert_eq!(
        parse_suffix("model(99999999999999999999)"),
        ("model".into(), None)
    );
    let (model, suffix) = parse_suffix("model(8192)");
    assert_eq!(model, "model");
    assert_eq!(suffix.and_then(|s| s.intent), Some(Intent::Budget(8192)));
}

// go: internal/thinking/intent_test.go::TestParseSuffix
#[test]
fn parse_suffix_table() {
    let level = |l: &str| Some(Intent::Level(l.into()));
    let suffix = |intent: Option<Intent>, tier: Option<&str>| {
        Some(Suffix {
            intent,
            tier: tier.map(str::to_owned),
        })
    };
    let cases = [
        ("m", "m", None),
        ("model(high)", "model", suffix(level("high"), None)),
        ("model(ultra)", "model", suffix(level("ultra"), None)),
        (
            "model(8192)",
            "model",
            suffix(Some(Intent::Budget(8192)), None),
        ),
        ("model(none)", "model", suffix(Some(Intent::None), None)),
        ("model(off)", "model", suffix(Some(Intent::None), None)),
        ("model(auto)", "model", suffix(Some(Intent::Auto), None)),
        ("model(bogus)", "model", None),
        ("model()", "model()", None),
        ("model(a(b))", "model(a(b))", None),
        ("a(b) (high)", "a(b)", suffix(level("high"), None)),
        ("model(high)  ", "model", suffix(level("high"), None)),
        ("ns/model(low)", "ns/model", suffix(level("low"), None)),
        ("model(fast)", "model", suffix(None, Some("priority"))),
        ("model(standard)", "model", suffix(None, Some("default"))),
        (
            "cx/gpt-6.1-sol(fast)",
            "cx/gpt-6.1-sol",
            suffix(None, Some("priority")),
        ),
        (
            "cx/gpt-6.1-sol(xhigh,fast)",
            "cx/gpt-6.1-sol",
            suffix(level("xhigh"), Some("priority")),
        ),
        (
            "model(fast,low)",
            "model",
            suffix(level("low"), Some("priority")),
        ),
        (
            "openai/gpt-6.1-sol(high,standard)",
            "openai/gpt-6.1-sol",
            suffix(level("high"), Some("default")),
        ),
    ];
    for (input, clean, want) in cases {
        assert_eq!(parse_suffix(input), (clean.to_owned(), want), "{input}");
    }
    assert_eq!(strip_suffix("m(low)"), "m");
}

// go: internal/thinking/intent_test.go::TestStrip
#[test]
fn strip_removes_every_dialect_and_keeps_the_model() {
    let mut body = json!({
        "model": "m", "thinking": {"type": "enabled"}, "reasoning_effort": "high",
        "reasoning": {"effort": "high"}, "thinkingConfig": {"thinkingLevel": "high"},
        "enable_thinking": true, "thinking_budget": 100.0, "output_config": {"effort": "high"},
        "generationConfig": {"thinkingConfig": {}},
        "request": {"generationConfig": {"thinkingConfig": {}}},
        "params": {"reasoning_effort": "high", "thinking": {}},
    });
    assert!(strip(&mut body));
    for key in [
        "thinking",
        "reasoning_effort",
        "reasoning",
        "thinkingConfig",
        "enable_thinking",
        "thinking_budget",
        "output_config",
    ] {
        assert!(body.get(key).is_none(), "{key}");
    }
    assert!(body["generationConfig"].get("thinkingConfig").is_none());
    assert!(body["params"].get("reasoning_effort").is_none());
    assert_eq!(body["model"], "m");
}

// go: internal/thinking/intent_dialect_test.go::TestOpenAIThinkingDisplayDialects
#[test]
fn display_dialects_and_capture_masking() {
    // (body, raw display, capture mode, capture display); None mode = capture is nil.
    let cases: Vec<(Value, &str, Option<(Intent, &str)>)> = vec![
        (
            json!({"reasoning": {"summary": "detailed"}}),
            "summarized",
            None,
        ),
        (
            json!({"reasoning": {"summary": "auto", "effort": "high"}}),
            "summarized",
            Some((Intent::Level("high".into()), "summarized")),
        ),
        (json!({"reasoning": {"summary": "none"}}), "", None),
        (
            json!({"reasoning": {"effort": "high"}, "reasoning_effort": "high"}),
            "",
            Some((Intent::Level("high".into()), "")),
        ),
        (
            json!({"reasoning": "x", "reasoning_effort": "high"}),
            "summarized",
            Some((Intent::Level("high".into()), "summarized")),
        ),
        (
            json!({"reasoning_effort": "high"}),
            "summarized",
            Some((Intent::Level("high".into()), "summarized")),
        ),
        (
            json!({"reasoning_effort": "none"}),
            "summarized",
            Some((Intent::None, "")),
        ),
        (json!({"reasoning_effort": ""}), "", None),
        (
            json!({"reasoning": {"enabled": true, "summary": "auto"}}),
            "summarized",
            Some((Intent::Auto, "summarized")),
        ),
        (
            json!({"reasoning": {"enabled": false}}),
            "",
            Some((Intent::None, "")),
        ),
        (
            json!({"thinking": {"type": "enabled", "budget_tokens": 1000.0}}),
            "",
            Some((Intent::Budget(1000), "")),
        ),
        (
            json!({"thinkingConfig": {"thinkingLevel": "high"}}),
            "",
            Some((Intent::Level("high".into()), "")),
        ),
        (
            json!({"enable_thinking": true}),
            "",
            Some((Intent::Auto, "")),
        ),
        (
            json!({"output_config": {"effort": "high"}}),
            "",
            Some((Intent::Level("high".into()), "")),
        ),
    ];
    for (body, display, capture) in cases {
        assert_eq!(openai_thinking_display(&body), display, "{body}");
        let got = capture_thinking(&body).map(|c| (c.intent, c.display));
        assert_eq!(got, capture, "{body}");
    }
}

// go: internal/thinking/intent_dialect_test.go::TestStripDialectKeys
#[test]
fn strip_keeps_siblings_and_non_map_containers() {
    let mut body = json!({"model": "m", "generationConfig": {"thinkingConfig": {"thinkingBudget": 0.0}, "temperature": 0.5},
        "request": {"generationConfig": {"thinkingConfig": {"thinkingLevel": "high"}, "maxOutputTokens": 1024.0}},
        "params": {"reasoning_effort": "high", "thinking": {"type": "enabled"}, "temperature": 0.2},
        "reasoning_config": {"effort": "high"}, "thinking_budget_bytes": 1.0,
        "messages": [{"role": "user", "content": "hi"}]});
    assert!(strip(&mut body));
    assert!(body["generationConfig"].get("thinkingConfig").is_none());
    assert_eq!(body["generationConfig"]["temperature"], 0.5);
    assert!(
        body["request"]["generationConfig"]
            .get("thinkingConfig")
            .is_none()
    );
    assert_eq!(
        body["request"]["generationConfig"]["maxOutputTokens"],
        1024.0
    );
    assert!(
        body["params"].get("reasoning_effort").is_none()
            && body["params"].get("thinking").is_none()
    );
    assert_eq!(body["params"]["temperature"], 0.2);
    assert!(body.get("reasoning_config").is_some() && body.get("thinking_budget_bytes").is_some());
    assert!(body.get("messages").is_some());
    for untouched in [
        json!({"model": "m", "params": "string"}),
        json!({"model": "m", "generationConfig": "string"}),
        json!({"model": "m", "request": {"generationConfig": "string"}}),
    ] {
        let mut copy = untouched.clone();
        assert!(!strip(&mut copy));
        assert_eq!(copy, untouched);
    }
}

// go: internal/thinking/intent_config_test.go::TestNormalizeThinkingConfig
#[test]
fn thinking_block_survives_only_user_final_turns() {
    let mut user = json!({"thinking": {"type": "enabled"}, "messages": [{"role": "assistant", "content": "x"}, {"role": "user", "content": "y"}]});
    normalize_thinking_config(&mut user);
    assert!(user.get("thinking").is_some());
    let mut tool = json!({"thinking": {"type": "enabled"}, "reasoning_effort": "high",
        "messages": [{"role": "user", "content": "y"}, {"role": "assistant", "content": "x"}]});
    assert!(normalize_thinking_config(&mut tool));
    assert!(tool.get("thinking").is_none());
    assert_eq!(tool["reasoning_effort"], "high");
    let mut empty = json!({"thinking": {"type": "enabled"}});
    normalize_thinking_config(&mut empty);
    assert!(empty.get("thinking").is_some());
}

// go: internal/thinking/intent_config_test.go::TestNormalizeThinkingConfigDialectKeys
#[test]
fn thinking_gate_applies_to_messages_and_contents_only() {
    let turn = |role: &str| json!([{"role": role, "content": "x"}]);
    let think = || json!({"type": "enabled"});
    let cases = [
        (json!({"thinking": think(), "messages": turn("user")}), true),
        (
            json!({"thinking": think(), "messages": turn("assistant")}),
            false,
        ),
        (json!({"thinking": think(), "messages": turn("tool")}), true),
        (
            json!({"thinking": think(), "messages": turn("function")}),
            true,
        ),
        (json!({"thinking": think(), "contents": turn("user")}), true),
        (
            json!({"thinking": think(), "contents": turn("assistant")}),
            false,
        ),
        (json!({"thinking": think(), "messages": ["plain"]}), true),
        (json!({"thinking": think(), "messages": []}), true),
        (json!({"thinking": think(), "messages": "x"}), true),
        (json!({"thinking": think()}), true),
    ];
    for (mut body, survives) in cases {
        normalize_thinking_config(&mut body);
        assert_eq!(body.get("thinking").is_some(), survives, "{body}");
    }
    let mut body = json!({"thinking": think(), "reasoning_effort": "high", "output_config": {"effort": "high"},
        "reasoning": {"effort": "high"}, "enable_thinking": true, "thinking_budget": 1024.0, "messages": turn("assistant")});
    normalize_thinking_config(&mut body);
    assert!(body.get("thinking").is_none());
    for key in [
        "reasoning_effort",
        "output_config",
        "reasoning",
        "enable_thinking",
        "thinking_budget",
    ] {
        assert!(body.get(key).is_some(), "{key} dropped");
    }
}

// go: internal/thinking/gemini_test.go::TestGeminiConfigIncludeThoughtsDefault
#[test]
fn gemini_include_thoughts_defaults() {
    let supported: Vec<String> = ["minimal", "low", "medium", "high"]
        .map(String::from)
        .to_vec();
    let cfg = |intent: Intent, include: Option<bool>, supported: &[String]| {
        gemini_config(Some(&intent), "gemini-level", include, supported)
            .0
            .unwrap()
    };
    let active = cfg(Intent::Level("high".into()), None, &supported);
    assert_eq!(
        (&active["includeThoughts"], &active["thinkingLevel"]),
        (&json!(true), &json!("high"))
    );
    let off = cfg(Intent::None, None, &supported);
    assert_eq!(
        (&off["includeThoughts"], &off["thinkingLevel"]),
        (&json!(false), &json!("minimal"))
    );
    let auto = cfg(Intent::Auto, None, &supported);
    assert_eq!(
        (&auto["includeThoughts"], &auto["thinkingLevel"]),
        (&json!(true), &json!("high"))
    );
}

// go: internal/thinking/gemini_test.go::TestGeminiConfigIncludeThoughtsOptOut
#[test]
fn gemini_include_thoughts_opt_out() {
    let supported: Vec<String> = ["minimal", "low", "medium", "high"]
        .map(String::from)
        .to_vec();
    let cfg = |intent: Intent, include: Option<bool>| {
        gemini_config(Some(&intent), "gemini-level", include, &supported)
            .0
            .unwrap()
    };
    let high = || Intent::Level("high".into());
    let out = cfg(high(), Some(false));
    assert_eq!(
        (&out["includeThoughts"], &out["thinkingLevel"]),
        (&json!(false), &json!("high"))
    );
    assert_eq!(cfg(high(), Some(true))["includeThoughts"], true);
    assert_eq!(cfg(high(), None)["includeThoughts"], true);
    let minimal = cfg(Intent::None, Some(true));
    assert_eq!(
        (&minimal["includeThoughts"], &minimal["thinkingLevel"]),
        (&json!(false), &json!("minimal"))
    );
}

// go: internal/thinking/gemini_test.go::TestGeminiConfigIncludeThoughtsClamp
#[test]
fn gemini_include_thoughts_after_clamp() {
    let supported: Vec<String> = ["low", "medium", "high"].map(String::from).to_vec();
    let cfg = |intent: Intent, include: Option<bool>| {
        gemini_config(Some(&intent), "gemini-level", include, &supported)
            .0
            .unwrap()
    };
    let clamped = cfg(Intent::None, None);
    assert_eq!(
        (&clamped["thinkingLevel"], &clamped["includeThoughts"]),
        (&json!("low"), &json!(true))
    );
    let opted_out = cfg(Intent::None, Some(false));
    assert_eq!(
        (&opted_out["includeThoughts"], &opted_out["thinkingLevel"]),
        (&json!(false), &json!("low"))
    );
    let high = cfg(Intent::Level("high".into()), None);
    assert_eq!(
        (&high["thinkingLevel"], &high["includeThoughts"]),
        (&json!("high"), &json!(true))
    );
}

// go: internal/thinking/clamp_test.go::TestClampDisableToMinimalJSON
#[test]
fn clamp_disable_to_minimal_dialects() {
    let cases = [
        (
            r#"{"reasoning_effort":"none"}"#,
            false,
            r#"{"reasoning_effort":"minimal"}"#,
        ),
        (
            r#"{"reasoning_effort":"off"}"#,
            false,
            r#"{"reasoning_effort":"minimal"}"#,
        ),
        (
            r#"{"reasoning_effort":"NONE"}"#,
            false,
            r#"{"reasoning_effort":"minimal"}"#,
        ),
        (
            r#"{"reasoning":{"effort":"none"}}"#,
            false,
            r#"{"reasoning":{"effort":"minimal"}}"#,
        ),
        (
            r#"{"reasoning":{"enabled":false}}"#,
            false,
            r#"{"reasoning":{"effort":"minimal"}}"#,
        ),
        (
            r#"{"thinking":{"type":"disabled"}}"#,
            false,
            r#"{"thinking":{"budget_tokens":1024,"type":"enabled"}}"#,
        ),
        (
            r#"{"reasoning_effort":"none"}"#,
            true,
            r#"{"reasoning_effort":"none"}"#,
        ),
        (
            r#"{"reasoning_effort":"high"}"#,
            false,
            r#"{"reasoning_effort":"high"}"#,
        ),
        (r#"{"model":"m"}"#, false, r#"{"model":"m"}"#),
        ("[1,2,3]", false, "[1,2,3]"),
    ];
    for (input, can_disable, want) in cases {
        let mut body = json_of(input);
        clamp_disable_to_minimal(&mut body, can_disable);
        assert_eq!(body, json_of(want), "{input}");
    }
}

// go: internal/thinking/clamp_test.go::TestClampDisableToMinimalJSONIsDeterministic
#[test]
fn clamp_disable_is_deterministic() {
    let body = json_of(
        r#"{"model":"m","reasoning_effort":"none","messages":[{"role":"user","content":"hi"}]}"#,
    );
    let mut first = body.clone();
    clamp_disable_to_minimal(&mut first, false);
    for _ in 0..50 {
        let mut again = body.clone();
        clamp_disable_to_minimal(&mut again, false);
        assert_eq!(
            serde_json::to_string(&again).unwrap(),
            serde_json::to_string(&first).unwrap()
        );
    }
}

// go: internal/thinking/clamp_test.go::TestClampDisableToMinimalJSONLeavesTheRestOfTheBodyIntact
#[test]
fn clamp_disable_leaves_the_rest_intact() {
    let mut body = json_of(r#"{"model":"m","reasoning_effort":"none","max_tokens":128}"#);
    assert!(clamp_disable_to_minimal(&mut body, false));
    assert_eq!(
        (
            &body["reasoning_effort"],
            &body["model"],
            &body["max_tokens"]
        ),
        (&json!("minimal"), &json!("m"), &json!(128))
    );
}
