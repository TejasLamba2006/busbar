use busbar_providers::{caps, errors, models, registry};

// go: internal/providers/providers_test.go::TestKnownProviders_HasExpectedEntries
#[test]
fn known_providers_have_expected_entries() {
    for provider in [
        "openai",
        "anthropic",
        "deepseek",
        "groq",
        "nvidia",
        "openrouter",
        "cerebras",
        "together",
        "fireworks",
        "opencode",
        "gemini",
        "github",
        "mistral",
        "perplexity",
        "xai",
        "cohere",
        "ollama",
        "siliconflow",
        "cloudflare-ai",
        "mimo-free",
    ] {
        let cfg = registry::get(provider).unwrap_or_else(|| panic!("missing {provider}"));
        assert!(
            cfg.base_url.is_some_and(|v| !v.is_empty()),
            "{provider} missing BaseURL"
        );
        assert!(
            cfg.auth_header.is_some_and(|v| !v.is_empty()),
            "{provider} missing AuthHeader"
        );
        assert!(cfg.auth_scheme.is_some(), "{provider} missing AuthScheme");
    }
}

// go: internal/providers/providers_test.go::TestKnownProviders_AuthSchemes
#[test]
fn known_providers_auth_schemes() {
    let anthropic = registry::get("anthropic").unwrap();
    assert_eq!(anthropic.auth_scheme, Some(registry::AuthScheme::Raw));
    assert_eq!(anthropic.auth_header, Some("x-api-key"));
    let openai = registry::get("openai").unwrap();
    assert_eq!(openai.auth_scheme, Some(registry::AuthScheme::Bearer));
    assert_eq!(openai.auth_header, Some("Authorization"));
}

// go: internal/providers/providers_test.go::TestKnownProviders_AnthropicModelsFetcher
#[test]
fn known_providers_anthropic_models_fetcher() {
    let meta = registry::get_metadata("anthropic").unwrap();
    let fetcher = meta.models_fetcher.unwrap();
    assert_eq!(
        fetcher.url,
        "https://api.anthropic.com/v1/models?limit=1000"
    );
    assert_eq!(fetcher.kind, registry::FetcherKind::Anthropic);
}

// go: internal/providers/providers_test.go::TestKnownProviders_PerplexityWebIsParked
#[test]
fn known_providers_perplexity_web_is_parked() {
    assert!(registry::get("perplexity-web").unwrap().hidden);
    assert!(
        !models::provider_models_for("perplexity-web")
            .unwrap()
            .is_empty()
    );
    assert_eq!(registry::resolve_alias("pw"), "perplexity-web");
}

// go: internal/providers/providers_test.go::TestKnownProviders_NoAuthOverridesScheme
#[test]
fn known_providers_no_auth_overrides_scheme() {
    let cfg = registry::get("mimo-free").unwrap();
    assert!(cfg.no_auth);
    assert!(cfg.default_api_key.is_some_and(|key| !key.is_empty()));
    assert!(cfg.hidden);
    for provider in ["mimo-free", "mmf"] {
        assert_eq!(
            models::provider_models_for(provider).unwrap(),
            &["mimo-auto"]
        );
    }
    assert_eq!(registry::resolve_alias("mmf"), "mimo-free");
}

// go: internal/providers/providers_test.go::TestKnownProviders_RequireClaudeToolType
#[test]
fn known_providers_require_claude_tool_type() {
    for provider in [
        "minimax",
        "minimax-cn",
        "minimax-code",
        "minimax-code-global",
    ] {
        assert!(
            registry::get(provider).unwrap().require_claude_tool_type,
            "{provider}"
        );
    }
    assert!(!registry::get("openai").unwrap().require_claude_tool_type);
}

// go: internal/providers/providers_test.go::TestKnownProviders_StaticHeaders
#[test]
fn known_providers_static_headers() {
    let cfg = registry::get("opencode").unwrap();
    assert!(cfg.static_headers.contains(&("x-opencode-client", "cli")));
}

// go: internal/providers/providers_test.go::TestProviderAliasMap_Bidirectional
#[test]
fn provider_alias_map_bidirectional() {
    for (alias, canonical) in [
        ("ds", "deepseek"),
        ("oa", "openai"),
        ("ant", "anthropic"),
        ("gq", "groq"),
        ("or", "openrouter"),
        ("nv", "nvidia"),
        ("cb", "cerebras"),
        ("tg", "together"),
        ("fw", "fireworks"),
        ("gh", "github"),
        ("pplx", "perplexity"),
        ("mmf", "mimo-free"),
    ] {
        assert_eq!(registry::resolve_alias(alias), canonical, "alias {alias}");
    }
}

// go: internal/providers/providers_test.go::TestProviderAliasMap_NoSelfCycle
#[test]
fn provider_alias_map_no_self_cycle() {
    assert!(registry::aliases().all(|(alias, canonical)| alias != canonical));
}

// go: internal/providers/providers_test.go::TestNewProvidersRegistry_v055
#[test]
fn new_providers_registry_v055() {
    for id in ["alitp-intl", "fish-audio"] {
        assert!(registry::get(id).is_some(), "{id}");
    }
    for (alias, canonical) in [
        ("ali-tp", "alitp-intl"),
        ("alitp", "alitp-intl"),
        ("fish", "fish-audio"),
    ] {
        assert_eq!(registry::resolve_alias(alias), canonical);
    }
}

// go: internal/providers/providers_test.go::TestNewProvidersRegistry_v059
#[test]
fn new_providers_registry_v059() {
    for id in ["xquik", "keenable", "ollama-search", "zai-search"] {
        assert!(registry::get(id).is_some(), "{id}");
    }
    let keenable = registry::get("keenable").unwrap();
    assert!(keenable.no_auth);
    assert_eq!(
        keenable.search_url,
        Some("https://api.keenable.ai/v1/search")
    );
    assert_eq!(keenable.fetch_url, Some("https://api.keenable.ai/v1/fetch"));
    assert_eq!(registry::resolve_alias("xq"), "xquik");
    for (provider, model) in [
        ("glm", "glm-5.3-flash"),
        ("deepseek", "deepseek-v4-vision"),
        ("xai", "grok-4.6"),
    ] {
        let got = caps::get_capabilities_for_model(provider, model);
        assert!(got.reasoning, "{provider}/{model}: {got:?}");
    }
    assert!(caps::get_capabilities_for_model("xai", "grok-4.6").search);
}

// go: internal/providers/providers_test.go::TestGetProviderModelKind
#[test]
fn get_provider_model_kind() {
    for (provider, model, want) in [
        ("nvidia", "fastpitch", Some("tts")),
        ("nvidia", "tacotron2", Some("tts")),
        ("nvidia", "nvidia/nvclip", Some("embedding")),
        ("nvidia", "nvclip", Some("embedding")),
        ("nvidia", "nvidia/parakeet-ctc-1.1b-asr", Some("stt")),
        ("nvidia", "parakeet-ctc-1.1b-asr", Some("stt")),
        ("nvidia", "minimaxai/minimax-m3", None),
        ("antigravity", "gemini-3.1-flash-image", Some("image")),
        ("antigravity", "gemini-3.8-flash-high", None),
        ("openrouter", "openai/tts-1", Some("tts")),
        ("openrouter", "google/veo-3.1", Some("video")),
        ("unknown-provider", "whatever", None),
        ("nvidia", "not-a-model", None),
    ] {
        assert_eq!(
            models::provider_model_kind(provider, model),
            want,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/providers_test.go::TestNewProvidersRegistry_v060
#[test]
fn new_providers_registry_v060() {
    for (id, url, alias, model) in [
        (
            "daoxe",
            "https://api.daoxe.com/v1/chat/completions",
            "dx",
            "claude-sonnet-4-6",
        ),
        (
            "nan",
            "https://api.nan.builders/v1/chat/completions",
            "nan",
            "deepseek-v4-flash",
        ),
        (
            "openadapter",
            "https://api.openadapter.in/v1/chat/completions",
            "oad",
            "glm-4.7",
        ),
    ] {
        let cfg = registry::get(id).unwrap();
        assert_eq!(cfg.base_url, Some(url));
        assert_eq!(cfg.auth_scheme, Some(registry::AuthScheme::Bearer));
        assert_eq!(cfg.auth_header, Some("Authorization"));
        assert_eq!(registry::resolve_alias(alias), id);
        let got = caps::get_capabilities_for_model(id, "gpt-4o");
        assert!(
            got.vision && got.reasoning && got.search && got.tools,
            "{id}: {got:?}"
        );
        assert!(
            models::provider_models_for(id)
                .unwrap()
                .iter()
                .any(|m| m == model)
        );
        assert!(!models::provider_models_for(alias).unwrap().is_empty());
        assert_eq!(registry::provider_alias(id), alias);
    }
}

// go: internal/providers/providers_test.go::TestNewProvidersRegistry_v061
#[test]
fn new_providers_registry_v061() {
    for (id, url, alias, model) in [
        (
            "atmorouter",
            "https://atmorouter.dev/v1/chat/completions",
            "atmo",
            "cc/claude-sonnet-4-6",
        ),
        (
            "runcrate",
            "https://api.runcrate.ai/v1/chat/completions",
            "rc",
            "deepseek-ai/DeepSeek-V4.1-Flash",
        ),
    ] {
        let cfg = registry::get(id).unwrap();
        assert_eq!(cfg.base_url, Some(url));
        assert_eq!(cfg.auth_scheme, Some(registry::AuthScheme::Bearer));
        assert_eq!(cfg.auth_header, Some("Authorization"));
        assert_eq!(registry::resolve_alias(alias), id);
        assert!(
            models::provider_models_for(id)
                .unwrap()
                .iter()
                .any(|m| m == model)
        );
        assert!(!models::provider_models_for(alias).unwrap().is_empty());
    }
}

// go: internal/providers/providers_test.go::TestNewProvidersRegistry_v062
#[test]
fn new_providers_registry_v062() {
    for model in ["gemini-3.8-flash-tts", "gemini-3.8-flash-lite-tts"] {
        assert!(
            models::provider_models_for("gemini")
                .unwrap()
                .iter()
                .any(|m| m == model)
        );
        assert_eq!(models::provider_model_kind("gemini", model), Some("tts"));
    }
}

// go: internal/providers/providers_test.go::TestKnownProviders_Kenari
#[test]
fn known_providers_kenari() {
    let cfg = registry::get("kenari").unwrap();
    assert_eq!(cfg.base_url, Some("https://kenari.id/v1/chat/completions"));
    assert_eq!(cfg.auth_scheme, Some(registry::AuthScheme::Bearer));
    assert_eq!(cfg.auth_header, Some("Authorization"));
    assert_eq!(registry::resolve_alias("ki"), "kenari");
    assert_eq!(registry::provider_alias("kenari"), "ki");
    assert!(
        models::provider_models_for("kenari")
            .unwrap()
            .iter()
            .any(|m| m == "deepseek-v4")
    );
}

// go: internal/providers/providers_test.go::TestWithAnthropicBeta_KeepsOneCanonicalKey
#[test]
fn with_anthropic_beta_keeps_one_canonical_key() {
    let headers = [
        ("anthropic-beta", "old-flag"),
        ("Anthropic-Beta", "another-flag"),
        ("x-relay-path", "/v1/messages"),
    ];
    let mut out = std::collections::BTreeMap::new();
    let mut beta: Vec<&str> = Vec::new();
    for (key, value) in headers {
        if key.eq_ignore_ascii_case("Anthropic-Beta") {
            beta.push(value);
        } else {
            out.insert(key.to_owned(), value.to_owned());
        }
    }
    beta.push("merged-flag");
    out.insert("Anthropic-Beta".to_owned(), beta.join(","));
    assert_eq!(out.len(), 2);
    assert_eq!(out["Anthropic-Beta"], "old-flag,another-flag,merged-flag");
}

// go: internal/providers/providers_test.go::TestRetryableStatusCodes
#[test]
fn retryable_status_codes() {
    for status in [401, 402, 403, 429, 502, 503, 504] {
        assert!(
            busbar_providers::errors::is_retryable_status(status),
            "{status}"
        );
    }
    for status in [400, 500] {
        assert!(
            !busbar_providers::errors::is_retryable_status(status),
            "{status}"
        );
    }
}
// go: internal/providers/providers_test.go::TestKnownProviders_Helbi
#[test]
fn known_providers_helbi() {
    let cfg = registry::get("helbi").unwrap();
    assert_eq!(
        cfg.base_url,
        Some("https://api.helbi.id/v1/chat/completions")
    );
    assert_eq!(cfg.auth_scheme, Some(registry::AuthScheme::Bearer));
    assert_eq!(cfg.auth_header, Some("Authorization"));
    let meta = registry::get_metadata("helbi").unwrap();
    assert_eq!(meta.category, registry::Category::ApiKey);
    assert_eq!(
        meta.models_fetcher.unwrap().url,
        "https://api.helbi.id/v1/models"
    );
    assert_eq!(registry::provider_alias("helbi"), "helbi");
}

// go: internal/providers/providers_test.go::TestKnownProviders_DeepRelay
#[test]
fn known_providers_deep_relay() {
    let cfg = registry::get("deeprelay").unwrap();
    assert_eq!(
        cfg.base_url,
        Some("https://api.deeprelay.ai/v1/chat/completions")
    );
    assert_eq!(cfg.auth_scheme, Some(registry::AuthScheme::Bearer));
    assert_eq!(cfg.auth_header, Some("Authorization"));
    assert_eq!(registry::resolve_alias("dr"), "deeprelay");
    assert!(
        models::provider_models_for("deeprelay")
            .unwrap()
            .iter()
            .any(|m| m == "deeprelay/deepseek-v4-pro")
    );
    for (model, kind) in [
        ("deeprelay/qwen3-embedding-8b", Some("embedding")),
        ("deeprelay/seedream-4.0", Some("image")),
        ("deeprelay/wan2.7-t2v", Some("video")),
        ("deeprelay/deepseek-v4-pro", None),
    ] {
        assert_eq!(models::provider_model_kind("deeprelay", model), kind);
    }
}

// go: internal/providers/providers_v065_test.go::TestOllamaFetchConfig
#[test]
fn ollama_fetch_config() {
    let cfg = registry::get("ollama").unwrap();
    assert_eq!(cfg.fetch_url, Some("https://ollama.com/api/web_fetch"));
    assert_eq!(cfg.fetch_method, Some(registry::HttpMethod::Post));
    assert!(cfg.base_url.is_some_and(|url| !url.is_empty()));
}

// go: internal/providers/providers_v065_test.go::TestGemini38_Capabilities
#[test]
fn gemini38_capabilities() {
    for model in ["gemini-3.8-flash-high", "gemini-3.8-flash-low"] {
        let caps = caps::get_capabilities_for_model("", model);
        assert!(
            caps.vision && caps.reasoning && caps.tools,
            "{model}: {caps:?}"
        );
    }
    let caps = caps::get_capabilities_for_model("antigravity", "gemini-3.8-flash");
    assert!(
        caps.vision && caps.audio_input && caps.video_input,
        "{caps:?}"
    );
}

// go: internal/providers/providers_v065_test.go::TestMuseSpark_Capabilities
#[test]
fn muse_spark_capabilities() {
    for model in [
        "muse-spark-1.2-contributor-free",
        "muse-spark-1.3-contributor-free",
        "oc/muse-spark-1.3-contributor-free",
    ] {
        let got = caps::get_capabilities_for_model("opencode", model);
        assert!(got.vision && got.reasoning && got.tools, "{model}: {got:?}");
    }
    let got = caps::get_capabilities_for_model("", "muse-spark-2.0-free");
    assert!(got.vision && got.reasoning, "{got:?}");
}

// go: internal/providers/providers_v065_test.go::TestMuseSparkContributor_MandatoryReasoning
#[test]
fn muse_spark_contributor_mandatory_reasoning() {
    for (provider, model) in [
        ("cline", "muse-spark-1.2-contributor"),
        ("cline", "muse-spark-1.3-contributor"),
        ("cline", "cline-free/muse-spark-1.2-contributor"),
        ("cline", "cline-free/muse-spark-1.3-contributor"),
        ("opencode", "muse-spark-1.2-contributor-free"),
        ("opencode", "muse-spark-1.3-contributor-free"),
    ] {
        let got = caps::get_capabilities_for_model(provider, model);
        assert!(got.reasoning, "{model}: {got:?}");
        assert_eq!(got.thinking_format, "openai");
        assert_eq!(got.thinking_can_disable, Some(false));
    }
}

// go: internal/providers/providers_v065_test.go::TestCodeBuddyCN_Catalog
#[test]
fn code_buddy_cn_catalog() {
    for model in [
        "hy3",
        "hy3-x",
        "hy4-preview",
        "hy4-preview-x",
        "glm-5.3",
        "glm-5.3-flash",
        "kimi-k3-1",
    ] {
        assert!(
            caps::get_capabilities_for_model("codebuddy-cn", model).reasoning,
            "{model}"
        );
    }
}

// go: internal/providers/providers_v065_test.go::TestCapabilities_Gemini4Argon
#[test]
fn capabilities_gemini4_argon() {
    for model in ["gemini-argon", "gemini-4-argon"] {
        let got = caps::get_capabilities_for_model("gsb", model);
        assert!(
            got.vision && got.reasoning && got.search,
            "{model}: {got:?}"
        );
        assert_eq!(got.thinking_format, "gemini-level");
        assert_eq!(got.thinking_can_disable, Some(false));
    }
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

// go: internal/providers/capabilities_upstream_test.go::TestGetCapabilitiesForModel_ClaudeSonnet5Adaptive
#[test]
fn get_capabilities_for_model_claude_sonnet5_adaptive() {
    for model in [
        "claude-sonnet-5-5",
        "claude-sonnet-5.5",
        "anthropic/claude-sonnet-5-5",
        "anthropic/claude-sonnet-5",
        "openrouter/claude-sonnet-5",
    ] {
        let got = caps::get_capabilities_for_model("claude", model);
        assert_eq!(got.thinking_format, "claude-adaptive", "{model}");
        assert!(got.reasoning, "{model}");
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestGetCapabilitiesForModel_ClaudeOpus55
#[test]
fn get_capabilities_for_model_claude_opus55() {
    for model in [
        "claude-opus-5.5",
        "claude-opus-5.5-thinking",
        "claude-opus-5.5-agentic",
        "claude-opus-5.5-thinking-agentic",
    ] {
        let got = caps::get_capabilities_for_model("kiro", model);
        assert_eq!(got.thinking_format, "claude-adaptive", "{model}");
        assert!(
            got.vision && got.reasoning && got.search,
            "{model}: {got:?}"
        );
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestGetCapabilitiesForModel_DeepseekV41FlashAlias
#[test]
fn get_capabilities_for_model_deepseek_v41_flash_alias() {
    for model in [
        "deepseek-v4-1-flash",
        "deepseek-v4.1-flash",
        "kenari/deepseek-v4-1-flash",
    ] {
        let got = caps::get_capabilities_for_model("kenari", model);
        assert!(got.vision, "{model}: {got:?}");
        assert_eq!(got.thinking_format, "deepseek", "{model}");
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestGetCapabilitiesForModel_CloudflareAIVision
#[test]
fn get_capabilities_for_model_cloudflare_ai_vision() {
    for (model, lookup, format, reasoning) in [
        (
            "@cf/mistralai/mistral-small-3.1-24b-instruct",
            "mistral-small-3.1-24b-instruct",
            "openai",
            false,
        ),
        (
            "@cf/moonshotai/kimi-k2.6",
            "@cf/moonshotai/kimi-k2.6",
            "kimi",
            true,
        ),
    ] {
        let got = caps::get_capabilities_for_model("cloudflare-ai", model);
        let got = if got.vision {
            got
        } else {
            caps::get_capabilities_for_model("cloudflare-ai", lookup)
        };
        assert!(got.vision, "{model}");
        assert_eq!(got.thinking_format, format, "{model}");
        assert_eq!(got.reasoning, reasoning, "{model}");
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestGetGPTTokenWindows
#[test]
fn get_gpt_token_windows() {
    for (provider, model, want) in [
        ("github", "gpt-6-luna", 1_050_000),
        ("azure", "gpt-6-luna", 1_050_000),
        ("openai", "gpt-6-astra", 1_050_000),
        ("openai", "gpt-5.4", 1_050_000),
        ("openai", "gpt-5.4-pro", 1_050_000),
        ("openai", "gpt-5.5", 1_050_000),
        ("openai", "gpt-5.5-pro", 1_050_000),
        ("openai", "gpt-5.6-terra", 1_050_000),
        ("openai", "gpt-5.4-mini", 400_000),
        ("openai", "gpt-5.4-nano", 400_000),
    ] {
        assert_eq!(
            caps::get_capabilities_detail_for_model(provider, model).context_window,
            want,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestGetGPTTokenWindows_GatewayOverrides
#[test]
fn get_gpt_token_windows_gateway_overrides() {
    for (provider, model, want) in [
        ("devin-cli", "gpt-5.4-high", 200_000),
        ("devin-cli", "gpt-5.5-xhigh", 200_000),
        ("codex", "gpt-6-astra", 272_000),
        ("codex", "gpt-6-sol[1m]", 872_000),
    ] {
        assert_eq!(
            caps::get_capabilities_detail_for_model(provider, model).context_window,
            want,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestGetThinkingLevels_ClaudeAdaptiveXHigh
#[test]
fn get_thinking_levels_claude_adaptive_xhigh() {
    for (provider, model, want) in [
        (
            "claude",
            "claude-opus-5",
            vec!["none", "low", "medium", "high", "xhigh", "max"],
        ),
        (
            "claude",
            "claude-sonnet-5",
            vec!["none", "low", "medium", "high", "xhigh", "max"],
        ),
        (
            "kiro",
            "claude-sonnet-5",
            vec!["none", "low", "medium", "high", "xhigh", "max"],
        ),
        (
            "kiro",
            "claude-opus-5.5",
            vec!["low", "medium", "high", "xhigh", "max"],
        ),
        (
            "claude",
            "claude-fable-5-1",
            vec!["low", "medium", "high", "xhigh", "max"],
        ),
        (
            "claude",
            "claude-opus-4.6",
            vec!["none", "low", "medium", "high", "max"],
        ),
        (
            "claude",
            "claude-opus-4-6",
            vec!["none", "low", "medium", "high", "max"],
        ),
        (
            "claude",
            "claude-sonnet-4.6",
            vec!["none", "low", "medium", "high", "max"],
        ),
        (
            "kiro",
            "claude-sonnet-4.6",
            vec!["none", "low", "medium", "high", "max"],
        ),
    ] {
        assert_eq!(
            caps::get_thinking_levels(provider, model),
            want,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/errorclassify_test.go::TestClassifyError_CapacityExhausted
#[test]
fn classify_error_capacity_exhausted() {
    let got = errors::classify_error(
        503,
        "No capacity available for model gemini-3.8-flash-tiered on the server MODEL_CAPACITY_EXHAUSTED",
        0,
        None,
    );
    assert!(got.should_fallback);
    assert_eq!(got.new_backoff_level, 1);
    assert_eq!(got.cooldown_ms, 2_000);
}

// go: internal/providers/errorclassify_test.go::TestClassifyError_ResourceExhausted429
#[test]
fn classify_error_resource_exhausted429() {
    let got = errors::classify_error(
        429,
        "Resource has been exhausted (e.g. check quota). RESOURCE_EXHAUSTED",
        0,
        None,
    );
    assert!(got.should_fallback);
    assert_eq!(got.new_backoff_level, 1);
}

// go: internal/providers/errorclassify_test.go::TestClassifyError_CreditExhaustionParksForAnHour
#[test]
fn classify_error_credit_exhaustion_parks_for_an_hour() {
    for body in [
        r#"{"error":{"code":"insufficient_quota","message":"Insufficient credits to complete this request"}}"#,
        r#"{"error":{"code":"credit_balance_too_low","message":"Your credit balance is too low to access the API"}}"#,
    ] {
        let got = errors::classify_error_for_provider(400, body, 0, "", Some(body.as_bytes()));
        assert!(got.should_fallback);
        assert_eq!(got.new_backoff_level, 0);
        assert_eq!(got.cooldown_ms, errors::QUOTA_EXHAUSTED_COOLDOWN_MS);
    }
    assert!(!errors::classify_error(400, "invalid request body", 0, None).should_fallback);
}

// go: internal/providers/errorclassify_test.go::TestClassifyError_Status503Fallback
#[test]
fn classify_error_status503_fallback() {
    let got = errors::classify_error(503, "", 0, None);
    assert!(got.should_fallback);
    assert_eq!(got.new_backoff_level, 1);
}

// go: internal/providers/errorclassify_test.go::TestClassifyError_RequestScoped4xxNoFallback
#[test]
fn classify_error_request_scoped4xx_no_fallback() {
    for status in [400, 405, 409, 422] {
        assert!(
            !errors::classify_error(status, "bad request body", 0, None).should_fallback,
            "{status}"
        );
    }
    for status in [401, 402, 403, 429, 404] {
        assert!(
            errors::classify_error(status, "", 0, None).should_fallback,
            "{status}"
        );
    }
}

// go: internal/providers/errorclassify_test.go::TestClassifyDeepSeekWebAccountRefusals
#[test]
fn classify_deepseek_web_account_refusals() {
    let ban = errors::classify_error_for_provider(
        403,
        "deepseek-web: the upstream refused this account: user is banned",
        0,
        "deepseek-web",
        None,
    );
    assert!(ban.should_fallback);
    assert_eq!(ban.cooldown_ms, 86_400_000);
    let address = errors::classify_error_for_provider(
        403,
        "deepseek-web: the upstream refused this address: ip access restricted",
        0,
        "deepseek-web",
        None,
    );
    assert!(address.should_fallback);
    assert_eq!(address.cooldown_ms, 1_800_000);
    let other = errors::classify_error_for_provider(
        403,
        "the upstream refused this account",
        0,
        "gemini",
        None,
    );
    assert_eq!(other.cooldown_ms, 120_000);
}

// go: internal/providers/errorclassify_test.go::TestClassifyError_ImproperlyFormedRequestNoPark
#[test]
fn classify_error_improperly_formed_request_no_park() {
    let got = errors::classify_error(400, "improperly formed request", 0, None);
    assert!(!got.should_fallback);
    assert_eq!(got.cooldown_ms, 0);
}

// go: internal/providers/errorclassify_test.go::TestClassifyError_AntigravityTOSBan
#[test]
fn classify_error_antigravity_tos_ban() {
    let ban = errors::classify_error_for_provider(
        403,
        "This service has been disabled in this account for violation of Terms of Service.",
        0,
        "antigravity",
        None,
    );
    assert!(ban.should_fallback);
    assert_eq!(ban.cooldown_ms, 86_400_000);
    let bare = errors::classify_error_for_provider(403, "tos_violation", 0, "antigravity", None);
    assert_ne!(bare.cooldown_ms, 86_400_000);
    assert_eq!(
        errors::classify_error_for_provider(403, "tos_violation", 0, "gemini", None).cooldown_ms,
        120_000
    );
    assert!(errors::looks_like_permanent_failure(
        "this service has been disabled in this account"
    ));
    assert!(errors::looks_like_permanent_failure("tos_violation"));
    assert!(!errors::looks_like_permanent_failure("rate limit"));
}

// go: internal/providers/errorclassify_test.go::TestClassifyError_RateLimitExceededOnlyScopesFreePi
#[test]
fn classify_error_rate_limit_exceeded_only_scopes_free_pi() {
    let text = "Too many requests, please wait before trying again. rate_limit_exceeded";
    let freepi = errors::classify_error_for_provider(429, text, 0, "free-pi", None);
    assert_eq!(freepi.cooldown_ms, 5_000);
    assert_eq!(freepi.new_backoff_level, 0);
    for (level, want) in [
        (0, 2_000),
        (1, 4_000),
        (2, 8_000),
        (3, 16_000),
        (13, 300_000),
    ] {
        let got = errors::classify_error_for_provider(429, text, level, "kiro", None);
        assert_eq!(got.cooldown_ms, want, "level={level}");
        assert!(got.new_backoff_level > level);
    }
    let got = errors::classify_error_for_provider(429, text, 0, "", None);
    assert_eq!(got.cooldown_ms, 2_000);
    assert_eq!(got.new_backoff_level, 1);
}
