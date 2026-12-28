use busbar_policy::pricing::{ModelPricing, get_pricing_for_model};
use busbar_providers::{caps, models, models_list, oauth, registry};

// go: internal/providers/upstream_20261026_models_test.go::TestUpstream20261026RegistryContainsKimiK31Pro
#[test]
fn upstream_20261026_kimi_catalog_entries_match() {
    for (provider, expected) in [
        ("opencode-go", "kimi-k3.1-pro"),
        ("ocg", "kimi-k3.1-pro"),
        ("commandcode", "moonshotai/Kimi-K3.1-Pro"),
        ("cmc", "moonshotai/Kimi-K3.1-Pro"),
    ] {
        assert!(
            models::provider_models_for(provider)
                .unwrap()
                .iter()
                .any(|model| model == expected),
            "{provider}"
        );
    }
    assert!(
        !models::provider_models_for("opencode")
            .unwrap()
            .iter()
            .any(|model| model == "kimi-k3.1-pro")
    );
}

// go: internal/providers/upstream_20261026_models_test.go::TestUpstream20261026CommandCodeKimiK31Pro
#[test]
fn upstream_20261026_commandcode_kimi_catalog_entry_matches() {
    assert!(
        models::provider_models_for("commandcode")
            .unwrap()
            .iter()
            .any(|model| model == "moonshotai/Kimi-K3.1-Pro")
    );
}

// go: internal/providers/upstream_20261026_models_test.go::TestUpstream20261026KimiK31ProCapabilities
#[test]
fn upstream_20261026_kimi_capabilities_match() {
    let found = caps::get_capabilities_for_model("opencode-go", "kimi-k3.1-pro");
    assert!(found.reasoning && found.vision && found.video_input);
    assert_eq!(found.thinking_format, "kimi");
    assert_eq!(found.thinking_can_disable, Some(false));
    assert_eq!(
        (found.context_window, found.max_output),
        (1_048_576, 131_072)
    );
    assert!(caps::get_thinking_levels("opencode-go", "kimi-k3.1-pro").contains(&"max"));
}

// go: internal/providers/upstream_20261026_models_test.go::TestUpstream20261026OpencodeDeepseekFreeContextCap
#[test]
fn upstream_20261026_opencode_free_deepseek_cap_matches() {
    let found = caps::get_capabilities_for_model("opencode", "deepseek-v4.1-flash-free");
    assert_eq!((found.context_window, found.max_output), (330_000, 128_000));
    assert!(found.reasoning && found.vision);
    assert_eq!(found.thinking_format, "deepseek");
    assert!(found.max_output <= found.context_window);
}

// go: internal/providers/thinking_levels_test.go::TestCodexModelLevels
#[test]
fn codex_model_thinking_levels_match() {
    for (provider, model, expected) in [
        (
            "codex",
            "gpt-6-sol",
            Some(vec!["low", "medium", "high", "xhigh", "max"]),
        ),
        (
            "codex",
            "gpt-6-luna",
            Some(vec!["low", "medium", "high", "xhigh", "max"]),
        ),
        (
            "codex",
            "gpt-6-sol(high)",
            Some(vec!["low", "medium", "high", "xhigh", "max"]),
        ),
        ("codex", "gpt-5.6-sol", None),
        ("cx", "gpt-6-sol", None),
    ] {
        assert_eq!(
            caps::codex_model_levels(provider, model).map(|levels| levels.to_vec()),
            expected,
            "{provider}/{model}"
        );
    }
    assert_eq!(
        caps::get_thinking_levels("codex", "gpt-5.6-sol"),
        [
            "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"
        ]
    );
}

// go: internal/providers/minimax_code_test.go::TestMiniMaxCodeRegistry
#[test]
fn minimax_code_registry_is_complete() {
    for (provider, url, alias) in [
        (
            "minimax-code",
            "https://agent.minimax.cn/mavis/api/v1/llm/v1/messages",
            "mmc",
        ),
        (
            "minimax-code-global",
            "https://agent.minimax.io/mavis/api/v1/llm/v1/messages",
            "mmg",
        ),
    ] {
        let config = registry::get(provider).expect("provider config");
        assert_eq!(config.base_url, Some(url));
        assert_eq!(config.format, Some(registry::ProviderFormat::Claude));
        assert_eq!(config.auth_header, Some("Authorization"));
        assert_eq!(config.auth_scheme, Some(registry::AuthScheme::Bearer));
        for expected in [
            ("User-Agent", "MiniMaxAgent"),
            ("X-Mavis-Agent-Id", "main"),
            ("anthropic-version", "2023-06-01"),
        ] {
            assert!(
                config.static_headers.contains(&expected),
                "{provider}: {expected:?}"
            );
        }
        assert_eq!(registry::provider_alias(provider), alias);
        assert_eq!(registry::resolve_alias(alias), provider);
        assert_eq!(
            oauth::refresh_lead(provider),
            std::time::Duration::from_secs(600)
        );
    }
}

// go: internal/providers/minimax_code_test.go::TestMiniMaxCodeSitesAreNotAliased
#[test]
fn minimax_code_sites_remain_distinct() {
    for alias in ["mmc", "mmg", "minimax-code", "minimax-code-global"] {
        assert!(matches!(
            registry::resolve_alias(alias),
            "minimax-code" | "minimax-code-global"
        ));
    }
    assert_ne!(
        registry::resolve_alias("mmc"),
        registry::resolve_alias("mmg")
    );
    assert_eq!(registry::resolve_alias("mm"), "minimax");
}

// go: internal/providers/minimax_code_test.go::TestMiniMaxCodeModels
#[test]
fn minimax_code_model_catalogs_match() {
    for provider in ["minimax-code", "minimax-code-global"] {
        let catalog = models::provider_models_for(provider).expect("model catalog");
        for model in [
            "MiniMax-M3.1-Flash-Preview",
            "MiniMax-M3",
            "MiniMax-M2.7",
            "MiniMax-M2.7-highspeed",
        ] {
            assert!(
                catalog.iter().any(|found| found == model),
                "{provider}/{model}"
            );
        }
    }
}

// go: internal/providers/minimax_code_test.go::TestMiniMaxCodeThinkingLevels
#[test]
fn minimax_code_thinking_levels_match() {
    for (provider, model, expected) in [
        (
            "minimax-code",
            "MiniMax-M3.1-Flash-Preview",
            vec!["low", "medium", "high", "xhigh", "max"],
        ),
        ("minimax-code", "MiniMax-M3", vec!["none", "high"]),
        (
            "minimax-code",
            "MiniMax-M2.7",
            vec!["low", "medium", "high", "xhigh", "max"],
        ),
        (
            "minimax-code-global",
            "MiniMax-M3.1-Flash-Preview",
            vec!["low", "medium", "high", "xhigh", "max"],
        ),
        ("minimax-code-global", "MiniMax-M3", vec!["none", "high"]),
        ("mmc", "MiniMax-M3", vec!["none", "high"]),
        (
            "mmg",
            "MiniMax-M3.1-Flash-Preview",
            vec!["low", "medium", "high", "xhigh", "max"],
        ),
    ] {
        assert_eq!(
            caps::get_thinking_levels(provider, model),
            expected,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/minimax_code_test.go::TestMiniMaxCodeCapabilities
#[test]
fn minimax_code_capabilities_match_both_sites() {
    for (model, vision, can_disable) in [
        ("MiniMax-M3.1-Flash-Preview", true, false),
        ("MiniMax-M3", true, true),
        ("MiniMax-M2.7", false, false),
        ("MiniMax-M2.7-highspeed", false, false),
    ] {
        let local = caps::get_capabilities_for_model("minimax-code", model);
        assert_eq!(local.thinking_format, "claude-adaptive", "{model}");
        assert!(local.reasoning, "{model}");
        assert_eq!(local.vision, vision, "{model}");
        assert_eq!(local.can_disable_thinking(), can_disable, "{model}");
        assert_eq!(
            caps::get_capabilities_for_model("minimax-code-global", model),
            local,
            "{model}"
        );
    }
}

// go: internal/providers/upstream_20261026_models_test.go::TestUpstream20261026KimiK31ProPricing
#[test]
fn upstream_20261026_kimi_pricing_matches() {
    assert_eq!(
        get_pricing_for_model("opencode-go", "kimi-k3.1-pro"),
        Some(ModelPricing {
            input_per_1m: 2.0,
            output_per_1m: 10.0,
            cached_per_1m: 0.2,
            reasoning_per_1m: 10.0,
            cache_creation_per_1m: 2.0,
            long_context: None,
        })
    );
}

// go: internal/providers/commandcode_goat_test.go::TestCommandcodeGoatLiveCatalogSync
#[test]
fn commandcode_goat_catalog_format_and_windows_match() {
    let catalog = models::provider_models_for("commandcode-goat").expect("catalog");
    assert!(catalog.len() >= 90, "got {} models", catalog.len());
    for model in [
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-fable-5-2",
    ] {
        assert_eq!(
            models::commandcode_goat_target(model),
            models::WireFormat::Claude,
            "{model}"
        );
        assert!(
            models::get_model_formats("commandcode-goat", model)
                .is_some_and(|formats| formats.supports_format(models::WireFormat::Claude)),
            "{model}"
        );
    }
    for model in [
        "zai-org/GLM-5.3",
        "MiniMaxAI/MiniMax-M3",
        "Qwen/Qwen3.8-Max",
        "deepseek/deepseek-v4-pro",
    ] {
        assert_eq!(
            models::commandcode_goat_target(model),
            models::WireFormat::OpenAi,
            "{model}"
        );
    }
    for (model, window) in [
        ("MiniMaxAI/MiniMax-M2.5", 200_000),
        ("zai-org/GLM-5", 200_000),
        ("moonshotai/Kimi-K2.5", 256_000),
        ("zai-org/GLM-5.3", 1_000_000),
    ] {
        assert_eq!(
            models::commandcode_goat_context_window("commandcode-goat", model),
            Some(window),
            "{model}"
        );
    }
}

// go: internal/providers/commandcode_goat_test.go::TestCommandcodeGoatProviderAliases
#[test]
fn commandcode_goat_aliases_are_distinct_from_commandcode() {
    assert_eq!(registry::resolve_alias("cmc-goat"), "commandcode-goat");
    assert_eq!(registry::provider_alias("commandcode-goat"), "cmc-goat");
    assert!(models::is_commandcode_goat_provider("commandcode-goat"));
    assert!(models::is_commandcode_goat_provider("cmc-goat"));
    assert!(!models::is_commandcode_go_provider("commandcode-goat"));
}

// go: internal/providers/commandcode_goat_test.go::TestCommandcodeGoatCapabilities
#[test]
fn commandcode_goat_capabilities_and_formats_match() {
    for (model, format, context) in [
        ("claude-opus-5-5", "claude-adaptive", 1_000_000),
        ("zai-org/GLM-5.3", "openai", 1_000_000),
        ("zai-org/GLM-5.1", "openai", 200_000),
    ] {
        let found = caps::get_capabilities_for_model("commandcode-goat", model);
        assert_eq!(found.thinking_format, format, "{model}");
        assert_eq!(found.context_window, context, "{model}");
    }
    assert_eq!(
        caps::get_thinking_levels("commandcode-goat", "deepseek/deepseek-v4.1-flash"),
        ["none", "low", "high", "max"]
    );
    let formats = models::get_model_formats("commandcode-goat", "deepseek/deepseek-v4.1-flash")
        .expect("formats");
    assert!(formats.supports_format(models::WireFormat::OpenAiResponses));
    assert!(formats.supports_format(models::WireFormat::Claude));
}

// go: internal/providers/commandcode_goat_test.go::TestCommandcodeGoatModelsListURL
#[test]
fn commandcode_goat_models_url_matches_aliases() {
    for provider in ["commandcode-goat", "cmc-goat"] {
        assert_eq!(
            models_list::models_list_url(provider),
            "https://api.commandcode.ai/provider/v1/models"
        );
    }
}

// go: internal/providers/commandcode_goat_test.go::TestCommandcodeGoatInKnownProviders
#[test]
fn commandcode_goat_has_known_provider_config() {
    let config = registry::get("commandcode-goat").expect("known provider");
    assert!(
        config
            .base_url
            .is_some_and(|url| url.starts_with("https://api.commandcode.ai/provider/v1"))
    );
    assert_eq!(
        config.systemone_url,
        Some("https://api.commandcode.ai/provider/v1/systemone")
    );
    assert_eq!(config.auth_scheme, Some(registry::AuthScheme::Bearer));
    assert_eq!(config.auth_header, Some("Authorization"));
}
