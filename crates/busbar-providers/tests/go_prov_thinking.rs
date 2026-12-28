use busbar_providers::caps;

// go: internal/providers/thinking_levels_test.go::TestGetThinkingLevels_Parity
#[test]
fn get_thinking_levels_parity() {
    for (provider, model, want) in [
        (
            "codex",
            "gpt-5.6-sol",
            vec![
                "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
            ],
        ),
        (
            "codex",
            "gpt-5.6-terra",
            vec![
                "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
            ],
        ),
        (
            "codex",
            "gpt-5.6-luna",
            vec!["none", "minimal", "low", "medium", "high", "xhigh", "max"],
        ),
        (
            "codex",
            "gpt-5.6-sol-review",
            vec![
                "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
            ],
        ),
        (
            "codex",
            "gpt-5.6-terra-review",
            vec![
                "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
            ],
        ),
        (
            "codex",
            "gpt-5.6-luna-review",
            vec!["none", "minimal", "low", "medium", "high", "xhigh", "max"],
        ),
        (
            "kiro",
            "gpt-5.6-sol",
            vec!["none", "minimal", "low", "medium", "high", "xhigh"],
        ),
        (
            "codex",
            "gpt-5.3-codex",
            vec!["low", "medium", "high", "xhigh"],
        ),
        (
            "commandcode",
            "deepseek/deepseek-v4-pro",
            vec!["none", "low", "medium", "high", "xhigh", "max"],
        ),
        (
            "cmc",
            "moonshotai/Kimi-K2.7-Code",
            vec!["none", "low", "medium", "high", "xhigh", "max"],
        ),
        (
            "opencode",
            "deepseek-v4.1-flash-free",
            vec!["low", "high", "max"],
        ),
        (
            "opencode-zen",
            "deepseek-v4.1-flash-free",
            vec!["low", "high", "max"],
        ),
    ] {
        assert_eq!(
            caps::get_thinking_levels(provider, model),
            want,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/thinking_levels_test.go::TestGetThinkingLevels_NoReasoning
#[test]
fn get_thinking_levels_no_reasoning() {
    for (provider, model) in [
        ("kiro", "claude-sonnet-4.5"),
        ("kiro", "glm-5"),
        ("commandcode", ""),
    ] {
        assert!(
            caps::get_thinking_levels(provider, model).is_empty(),
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/thinking_levels_test.go::TestResolveKiroEffortPath
#[test]
fn resolve_kiro_effort_path() {
    for (model, want) in [
        ("claude-sonnet-4.5", ""),
        ("claude-sonnet-4-5", ""),
        ("claude-3-5-sonnet", ""),
        ("claude-sonnet-5", "output_config"),
        ("claude-opus-4.6", "output_config"),
        ("gpt-5.6-sol", "reasoning"),
        ("gpt-5.6-luna", "reasoning"),
        ("glm-5", ""),
        ("", ""),
    ] {
        assert_eq!(caps::kiro_effort_path(model), want, "{model}");
    }
}

// go: internal/providers/thinking_levels_test.go::TestMatchThinkingGlob
#[test]
fn match_thinking_glob() {
    for (pattern, model, want) in [
        ("*deepseek-v4.*", "deepseek/deepseek-v4.1-flash", true),
        ("*deepseek-v4.*", "deepseek-v4-flash", false),
        ("*deepseek-v4*", "deepseek/deepseek-v4-pro", true),
        ("*deepseek-v4.*", "deepseek-v3.2", false),
        ("glm-5.2", "glm-5.2", true),
        ("glm-5.2", "glm-5.2-flash", false),
        ("glm-5.3*", "glm-5.3-flash", true),
        ("*codex*", "gpt-5.3-codex", true),
        ("*codex*", "gpt-5.5", false),
        ("*gpt-5.6-sol*", "gpt-5.6-sol-review", true),
        ("*gpt-5.6-sol*", "gpt-5.6-luna", false),
    ] {
        assert_eq!(
            caps::match_allow_pattern(pattern, model),
            want,
            "{pattern}|{model}"
        );
    }
}

// go: internal/providers/providers_v065_test.go::TestClaudeFingerprint_21258
#[test]
fn claude_fingerprint_21258() {
    let cfg = busbar_providers::registry::get("claude").unwrap();
    let get = |name| {
        cfg.static_headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    };
    assert_eq!(
        get("User-Agent"),
        Some("claude-cli/2.1.337 (external, cli)")
    );
    assert_eq!(
        get("Anthropic-Beta"),
        Some(
            "claude-code-20250219,interleaved-thinking-2025-05-14,context-management-2025-06-27,per-turn-control-2026-07-01,mid-conversation-tool-changes-2026-07-01,inline-tools-2026-09-15,advisor-tool-2026-03-01,thinking-token-count-2026-05-13,advanced-tool-use-2025-11-20,effort-2025-11-24"
        )
    );
    assert_eq!(
        get("Anthropic-Dangerous-Direct-Browser-Access"),
        Some("true")
    );
    assert_eq!(get("X-App"), Some("cli"));
    assert_eq!(get("X-Stainless-Runtime-Version"), Some("v26.12.1"));
    assert_eq!(get("X-Stainless-Package-Version"), Some("0.128.0"));
    assert_eq!(get("X-Stainless-Helper-Method"), None);
}

// go: internal/providers/providers_v065_test.go::TestModelTokenLimits_Gemini38
#[test]
fn model_token_limits_gemini38() {
    let got = caps::get_capabilities_detail_for_model("", "gemini-3.8-flash-high");
    assert_eq!((got.context_window, got.max_output), (1_048_576, 65_536));
}

// go: internal/providers/providers_v065_test.go::TestThinkingLevels_Gemini4Argon
#[test]
fn thinking_levels_gemini4_argon() {
    for model in ["gemini-argon", "gemini-4-argon"] {
        assert_eq!(
            caps::get_thinking_levels("gsb", model),
            ["low", "medium", "high"]
        );
    }
}

// go: internal/providers/providers_v065_test.go::TestModelTokenLimits_Gemini4Argon
#[test]
fn model_token_limits_gemini4_argon() {
    for model in [
        "gemini-argon",
        "gemini-4-argon",
        "gsb/gemini-argon",
        "gemini-4-argon@think=high",
    ] {
        let got = caps::get_capabilities_detail_for_model("", model);
        assert_eq!(
            (got.context_window, got.max_output),
            (1_048_576, 65_536),
            "{model}"
        );
    }
}
