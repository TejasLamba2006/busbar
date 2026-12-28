use busbar_providers::caps;

// go: internal/providers/thinking_levels_glob_shadow_test.go::TestGetThinkingLevels_CodeBuddyRowsBeatGenericGlob
#[test]
fn codebuddy_rows_precede_generic_deepseek_glob() {
    for (provider, model, expected) in [
        ("codebuddy-cn", "deepseek-v4.1-flash", vec!["low", "high", "max"]),
        ("codebuddy-cn", "deepseek-v4-pro", vec!["low", "high", "xhigh"]),
        ("commandcode", "deepseek/deepseek-v4-pro", vec!["none", "low", "medium", "high", "xhigh", "max"]),
        ("codebuddy-cn", "kimi-k2.8-preview", vec!["low", "medium", "high"]),
        ("codebuddy-cn", "hy3", vec!["low", "high"]),
    ] {
        assert_eq!(caps::get_thinking_levels(provider, model), expected, "{provider}/{model}");
    }
}

// go: internal/providers/thinking_levels_compat_test.go::TestGetThinkingLevels_OpenAICompatGPT56Max
#[test]
fn openai_compat_nodes_offer_max_only_for_new_gpt_families() {
    for (model, expected_max) in [
        ("gpt-6-astra", true), ("gpt-6.1-sol", true), ("gpt-6-luna", true),
        ("gpt-5.6-sol", true), ("gpt-5.6-terra", true), ("gpt-5.6-luna", true),
        ("gpt-5", false),
    ] {
        assert_eq!(
            caps::get_thinking_levels("openai-compatible-chat-test", model).contains(&"max"),
            expected_max,
            "{model}"
        );
    }
    for model in ["gpt-6-astra", "gpt-5.6-sol"] {
        assert!(!caps::get_thinking_levels("openai", model).contains(&"max"), "{model}");
    }
}

// go: internal/providers/zengowindows_test.go::TestOpenCodeZenGoWindows
#[test]
fn opencode_zen_and_go_windows_match_feed() {
    for (provider, model, expected) in [
        ("opencode-zen", "ling-3.0-flash-fin-free", 262_144),
        ("opencode-zen", "nemotron-3-ultra-free", 1_000_000),
        ("opencode-zen", "nemotron-3.5-lightning-free", 262_144),
        ("opencode-zen", "muse-spark-1.3-contributor-free", 1_048_576),
        ("opencode-zen", "mimo-v2.6-flash-free", 1_048_576),
        ("opencode-zen", "hy4-flash-free", 1_048_576),
        ("opencode-zen", "claude-fable-5", 1_000_000),
        ("opencode-zen", "claude-opus-5", 1_000_000),
        ("opencode-zen", "gemini-3.8-flash", 1_048_576),
        ("opencode-zen", "gpt-6-astra", 1_050_000),
        ("opencode-go", "hy4-preview", 1_024_000), ("opencode-go", "hy4", 1_048_576),
        ("opencode-go", "hy4-flash-free", 1_048_576), ("opencode-go", "hy3", 256_000),
        ("opencode-go", "muse-spark-1.3-contributor", 1_048_576),
        ("opencode-go", "muse-spark-1.2-contributor", 1_048_576),
        ("opencode-go", "beam-free", 1_048_576), ("opencode-go", "glm-5.3-flash", 1_000_000),
        ("opencode-go", "kimi-k3", 1_048_576), ("opencode-go", "qwen3.8-max", 1_000_000),
        ("opencode-go", "space-bunny-free", 1_048_576), ("opencode-go", "claude-haiku-5-5", 1_000_000),
        ("ocz", "ling-3.0-flash-fin-free", 262_144), ("ocg", "hy4-preview", 1_024_000),
        ("oc", "hy4-flash-free", 1_048_576), ("ocz", "hy4-flash-free", 1_048_576),
        ("ocg", "hy4", 1_048_576), ("ocg", "hy4-flash-free", 1_048_576),
    ] {
        assert_eq!(caps::get_capabilities_detail_for_model(provider, model).context_window, expected, "{provider}/{model}");
    }
}
