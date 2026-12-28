use busbar_translator::thinking::{
    Intent, apply_request, budget_to_effort, budget_to_level, effort_to_budget,
    effort_to_gemini_level, level_for, normalize_openai_level, openai_level_for, to_budget,
    to_kimi_reasoning_effort, to_level,
};
use serde_json::{Value, json};

#[test]
fn test_level_maps() {
    for (level, budget) in [
        ("none", 0),
        ("minimal", 512),
        ("low", 1024),
        ("medium", 8192),
        ("high", 24576),
        ("xhigh", 32768),
        ("max", 128000),
    ] {
        assert_eq!(effort_to_budget(level), Some(budget));
    }
    assert_eq!(effort_to_budget("HIGH"), Some(24576));
    assert_eq!(effort_to_budget("bogus"), None);
    for (budget, expected) in [
        (0, ""),
        (-5, ""),
        (1, "minimal"),
        (768, "minimal"),
        (769, "low"),
        (4096, "low"),
        (4097, "medium"),
        (16384, "medium"),
        (16385, "high"),
        (24576, "high"),
        (28672, "high"),
        (28673, "xhigh"),
        (80384, "xhigh"),
        (80385, "max"),
        (128000, "max"),
    ] {
        assert_eq!(budget_to_level(budget), expected, "{budget}");
    }
    for (budget, expected) in [
        (0, ""),
        (2048, "low"),
        (2049, "medium"),
        (16384, "medium"),
        (16385, "high"),
    ] {
        assert_eq!(budget_to_effort(budget), expected);
    }
    for (input, expected) in [
        ("none", "minimal"),
        ("off", "minimal"),
        ("xhigh", "high"),
        ("max", "high"),
        ("medium", "medium"),
        ("ultra", "high"),
        ("banana", "high"),
        ("", "high"),
        ("minimal", "minimal"),
        ("low", "low"),
        ("high", "high"),
    ] {
        assert_eq!(effort_to_gemini_level(input), expected);
    }
    assert_eq!(normalize_openai_level("max", &[]), "xhigh");
    assert_eq!(
        normalize_openai_level(
            "max",
            &["none", "minimal", "low", "medium", "high", "xhigh"].map(str::to_owned),
        ),
        "xhigh"
    );
    assert_eq!(normalize_openai_level("ultra", &["max".into()]), "max");
    assert_eq!(normalize_openai_level("ultra", &["ultra".into()]), "ultra");
    for (intent, expected) in [
        (Intent::Level("low".into()), "low"),
        (Intent::Budget(24576), "high"),
        (Intent::Budget(-3), "medium"),
        (Intent::Auto, "auto"),
        (Intent::None, ""),
    ] {
        assert_eq!(to_level(Some(&intent)), expected);
    }
    assert_eq!(
        to_budget(Some(&Intent::Budget(100)), Some((1000, 5000))),
        Some(1000)
    );
    assert_eq!(
        to_budget(Some(&Intent::Budget(99999)), Some((1000, 5000))),
        Some(5000)
    );
    assert_eq!(
        to_budget(Some(&Intent::Level("high".into())), None),
        Some(24576)
    );
    assert_eq!(to_budget(Some(&Intent::Auto), None), Some(-1));
    assert_eq!(to_budget(Some(&Intent::Level("bogus".into())), None), None);
    assert_eq!(to_budget(Some(&Intent::None), None), None);
    assert_eq!(to_kimi_reasoning_effort(Some(&Intent::Auto)), "high");
    assert_eq!(
        to_kimi_reasoning_effort(Some(&Intent::Level("minimal".into())),),
        "low"
    );
    assert_eq!(
        to_kimi_reasoning_effort(Some(&Intent::Level("xhigh".into())),),
        "max"
    );
}

#[test]
fn test_to_kimi_reasoning_effort() {
    for (intent, expected) in [
        (Some(Intent::Auto), "high"),
        (Some(Intent::Level("minimal".into())), "low"),
        (Some(Intent::Level("xhigh".into())), "max"),
        (Some(Intent::Level("low".into())), "low"),
        (Some(Intent::Level("medium".into())), "medium"),
        (Some(Intent::Level("high".into())), "high"),
        (Some(Intent::Level("max".into())), "max"),
        (Some(Intent::None), ""),
        (Some(Intent::Level("ultra".into())), ""),
        (None, ""),
    ] {
        assert_eq!(to_kimi_reasoning_effort(intent.as_ref()), expected);
    }
}

#[test]
fn test_effort_to_thinking_level_unknown() {
    for (input, expected) in [
        ("ultra", "high"),
        ("xhigh", "high"),
        ("max", "high"),
        ("banana", "high"),
        ("", "high"),
        ("minimal", "minimal"),
        ("low", "low"),
        ("medium", "medium"),
        ("high", "high"),
        ("none", "minimal"),
        ("off", "minimal"),
    ] {
        assert_eq!(effort_to_gemini_level(input), expected);
    }
}

#[test]
fn test_normalize_open_ai_level_unknown() {
    for (level, supported, expected) in [
        ("banana", vec![], "medium"),
        ("", vec![], "medium"),
        ("high", vec![], "high"),
        ("minimal", vec![], "minimal"),
        ("max", vec!["none", "low", "medium", "high", "max"], "max"),
        (
            "max",
            vec!["none", "low", "medium", "high", "xhigh"],
            "xhigh",
        ),
        ("ultra", vec!["none", "low", "medium", "high", "max"], "max"),
    ] {
        assert_eq!(
            normalize_openai_level(
                level,
                &supported
                    .iter()
                    .map(|v| (*v).to_owned())
                    .collect::<Vec<_>>()
            ),
            expected
        );
    }
}

#[test]
fn test_level_for_preserves_auto() {
    for (level, supported, expected) in [
        ("auto", vec![], "auto"),
        (
            "auto",
            vec!["none", "minimal", "low", "medium", "high", "xhigh"],
            "auto",
        ),
        ("auto", vec!["none", "low", "medium", "high"], "auto"),
        ("low", vec![], "low"),
        ("low", vec!["none", "low", "medium", "high", "xhigh"], "low"),
        ("medium", vec![], "medium"),
        ("high", vec![], "high"),
        ("max", vec![], "xhigh"),
        ("ultra", vec!["max"], "max"),
    ] {
        assert_eq!(
            level_for(
                level,
                &supported
                    .iter()
                    .map(|v| (*v).to_owned())
                    .collect::<Vec<_>>()
            ),
            expected
        );
    }
}

#[test]
fn test_open_ai_level_for_resolves_auto_to_high() {
    for (level, supported, expected) in [
        ("auto", vec![], "high"),
        (
            "auto",
            vec!["none", "minimal", "low", "medium", "high", "xhigh"],
            "high",
        ),
        ("auto", vec!["none", "low", "medium", "high"], "high"),
        ("low", vec![], "low"),
        ("low", vec!["none", "low", "medium", "high", "xhigh"], "low"),
        ("medium", vec![], "medium"),
        ("high", vec![], "high"),
        ("max", vec![], "xhigh"),
        ("ultra", vec!["max"], "max"),
    ] {
        assert_eq!(
            openai_level_for(
                level,
                &supported
                    .iter()
                    .map(|v| (*v).to_owned())
                    .collect::<Vec<_>>()
            ),
            expected
        );
    }
}

#[test]
fn test_writer_levels_stay_inside_the_provider_vocabulary() {
    for (target, capability, model, output_path) in [
        ("openai", "openai", "gpt-5.3-codex", "/reasoning_effort"),
        (
            "claude",
            "claude-adaptive",
            "claude-opus-4.7",
            "/output_config/effort",
        ),
        ("openai", "step", "step-5-preview", "/reasoning_effort"),
        (
            "commandcode",
            "commandcode",
            "deepseek/deepseek-v4.1-flash",
            "/reasoning_effort",
        ),
        (
            "gemini",
            "gemini-level",
            "gemini-3-pro",
            "/generationConfig/thinkingConfig/thinkingLevel",
        ),
    ] {
        for asked in ["banana", "ultra"] {
            let mut body = json!({"model":model,"reasoning_effort":asked});
            assert!(apply_request(&mut body, target, capability, None));
            let emitted = body
                .pointer(output_path)
                .and_then(Value::as_str)
                .unwrap_or_default();
            assert_ne!(
                emitted, asked,
                "{target}: client level reached wire verbatim"
            );
            assert!(
                matches!(
                    emitted,
                    "none" | "auto" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                ),
                "{target} emitted {emitted:?} for {asked:?}: {body}"
            );
        }
    }
}
