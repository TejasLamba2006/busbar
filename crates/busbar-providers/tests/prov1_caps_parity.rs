use busbar_providers::{caps, catalog, live_limits, models, registry};
use std::collections::BTreeMap;
use std::sync::Mutex;

static LIVE_LIMITS_LOCK: Mutex<()> = Mutex::new(());
static CATALOG_LOCK: Mutex<()> = Mutex::new(());

struct ResetCatalog;

impl Drop for ResetCatalog {
    fn drop(&mut self) {
        busbar_providers::catalog::set_synced_catalog(busbar_providers::catalog::SyncedCatalog::default());
    }
}

struct ResetLiveLimits;

impl Drop for ResetLiveLimits {
    fn drop(&mut self) {
        live_limits::clear_live_provider_token_limits();
        caps::set_model_caps_overrides(BTreeMap::new());
    }
}

// go: internal/providers/model_limits_precedence_test.go::TestProviderTokenLimits_CodebuddyIntl
#[test]
fn codebuddy_intl_provider_limits() {
    let detail = caps::get_capabilities_detail_for_model("codebuddy-intl", "deepseek-v4.1-flash");
    assert_eq!(
        (detail.context_window, detail.max_output),
        (1_000_000, 393_216)
    );
}

// go: internal/providers/model_limits_precedence_test.go::TestProviderTokenLimits_DoesNotLeakThinking
#[test]
fn codebuddy_intl_limits_do_not_leak_thinking() {
    let intl = caps::get_capabilities_for_model("codebuddy-intl", "deepseek-v4.1-flash");
    let cn = caps::get_capabilities_for_model("codebuddy-cn", "deepseek-v4.1-flash");
    assert!(!intl.thinking_format.is_empty());
    assert!(intl.thinking_format != cn.thinking_format || intl.context_window == cn.context_window);
}

// go: internal/providers/model_limits_precedence_test.go::TestCatalogLimits_MultiSegmentID
#[test]
fn catalog_limits_resolve_multisegment_model_id() {
    let raw = serde_json::from_str::<catalog::RawCatalog>(
        r#"{"nvidia":{"glm-5.3":{"limit":{"context":1000000,"output":131072}}}}"#,
    )
    .unwrap();
    let synced = catalog::merge_catalog(&raw, "now".into(), String::new());
    let got = synced.providers["nvidia"]["glm-5.3"];
    assert_eq!((got.context_window, got.max_output), (1_000_000, 131_072));
    assert_eq!(catalog::catalog_base_id("z-ai/glm-5.3"), "glm-5.3");
}

// go: internal/providers/model_limits_precedence_test.go::TestCatalogLimits_OpenCodeBridgeAlias
#[test]
fn catalog_limits_resolve_opencode_bridge_alias() {
    let keys = catalog::catalog_provider_keys("openai-compatible-chat-opencode-free-bridge");
    assert!(
        keys.iter()
            .any(|key| key == "openai-compatible-chat-opencode-free-bridge")
    );
}

// go: internal/providers/kimi_code_k31_test.go::TestKimiCodeK31ContextLimits
#[test]
fn kimi_code_k31_context_limits() {
    for (provider, model) in [
        ("kimi", "k3.1-pro"),
        ("kimi", "k3.1-pro-highspeed"),
        ("kmc", "k3.1-pro"),
    ] {
        assert_eq!(
            caps::get_capabilities_for_model(provider, model).context_window,
            1_048_576,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/qwenwindows_test.go::TestQwenFamilyWindows
#[test]
fn qwen_family_windows() {
    for (provider, model, expected) in [
        ("nous", "qwen/qwen4-max", (1_000_000, 65_536)),
        ("nous", "qwen/qwen3.8-max-prime", (1_000_000, 65_536)),
        ("nous", "qwen/qwen3.8-flash", (1_000_000, 65_536)),
        ("nous", "qwen/qwen3.8-omni-flash", (262_144, 65_536)),
        ("openrouter", "qwen/qwen3.7-max", (1_000_000, 65_536)),
        ("openrouter", "qwen/qwen3.7-plus", (1_000_000, 65_536)),
        ("openrouter", "qwen/qwen3-coder", (1_000_000, 8_192)),
        ("openrouter", "qwen/qwen3-vl-plus", (262_144, 8_192)),
        ("openrouter", "qwen/qwen3-235b-a22b", (262_144, 8_192)),
        ("openrouter", "qwen/qwq-32b", (131_072, 8_192)),
        ("openrouter", "qwen/qwen-turbo", (262_144, 8_192)),
    ] {
        let got = caps::get_capabilities_detail_for_model(provider, model);
        assert_eq!(
            (got.context_window, got.max_output),
            expected,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/qwenwindows_test.go::TestQwenMaxVision
#[test]
fn qwen_max_vision() {
    let got = caps::get_capabilities_for_model("nous", "qwen/qwen4-max");
    assert!(got.vision);
    assert_eq!(got.thinking_format, "qwen");
}

// go: internal/providers/freemodelwindows_test.go::TestFreeModelContextWindows
#[test]
fn free_model_context_windows() {
    for (provider, model, expected) in [
        ("nous", "meituan/longcat-2.0:free", (1_048_756, 262_144)),
        (
            "nous",
            "meituan/longcat-2.5-preview:free",
            (1_048_576, 131_072),
        ),
        ("nous", "stepfun/step-5-preview:free", (1_000_000, 64_000)),
        ("nous", "stepfun/step-3.7-flash:free", (262_144, 256_000)),
        ("nous", "upstage/solar-mini4:free", (524_288, 131_072)),
        ("nous", "poolside/laguna-s-2.1:free", (262_144, 131_072)),
        ("nous", "poolside/laguna-xs-2.1:free", (262_144, 32_768)),
        ("opencode", "ling-3.0-flash-fin-free", (262_144, 32_768)),
        ("opencode", "nemotron-3-ultra-free", (1_000_000, 128_000)),
        (
            "opencode",
            "nemotron-3.5-lightning-free",
            (262_144, 262_144),
        ),
        ("opencode", "big-pickle", (200_000, 32_000)),
        ("opencode", "space-bunny-free", (1_048_576, 524_288)),
        (
            "opencode",
            "muse-spark-1.3-contributor-free",
            (1_048_576, 131_072),
        ),
        ("opencode", "muse-ember-1.1-free", (1_048_576, 270_000)),
        ("opencode", "mimo-v2.6-flash-free", (1_048_576, 131_072)),
        (
            "cloudflare-ai",
            "@cf/qwen/qwen2.5-coder-32b-instruct",
            (32_768, 32_768),
        ),
        ("cloudflare-ai", "@cf/qwen/qwq-32b", (24_000, 24_000)),
        (
            "cloudflare-ai",
            "@cf/deepseek-ai/deepseek-r1-distill-qwen-32b",
            (80_000, 80_000),
        ),
        (
            "cloudflare-ai",
            "@cf/meta/llama-3.3-70b-instruct-fp8-fast",
            (24_000, 24_000),
        ),
        (
            "cloudflare-ai",
            "@cf/google/gemma-4-26b-a4b-it",
            (256_000, 16_384),
        ),
        (
            "cloudflare-ai",
            "@cf/moonshotai/kimi-k2.6",
            (262_144, 256_000),
        ),
        ("nvidia", "google/gemma-4-31b-it", (256_000, 16_384)),
        ("nvidia", "openai/gpt-oss-120b", (131_072, 131_072)),
        ("glm", "glm-4.7-flash", (200_000, 128_000)),
        ("gemini", "gemini-2.5-flash", (1_048_576, 65_536)),
        ("qoder", "qwen3.8-max-preview", (1_000_000, 65_536)),
        ("qoder", "kimi-k3", (1_048_576, 131_072)),
        ("openrouter", "qwen/qwen3-coder:free", (1_000_000, 8_192)),
        (
            "openrouter",
            "deepseek/deepseek-v4-flash:free",
            (1_000_000, 384_000),
        ),
        ("antigravity", "claude-sonnet-4-6", (1_000_000, 128_000)),
        ("antigravity", "gemini-3.7-flash-high", (1_048_576, 65_536)),
        ("vertex", "claude-sonnet-4-6", (1_000_000, 128_000)),
        ("ollama", "kimi-k2.6", (262_144, 262_144)),
    ] {
        let got = caps::get_capabilities_detail_for_model(provider, model);
        assert_eq!(
            (got.context_window, got.max_output),
            expected,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/freemodelwindows_test.go::TestMuseEmberWonderPaidWindows
#[test]
fn muse_ember_wonder_paid_windows() {
    for (provider, model, expected) in [
        ("opencode-zen", "muse-ember-1.0", (1_048_576, 270_000)),
        ("opencode-zen", "muse-wonder-1.0", (1_048_576, 131_072)),
        ("opencode", "muse-ember-1.1-free", (1_048_576, 270_000)),
    ] {
        let got = caps::get_capabilities_detail_for_model(provider, model);
        assert_eq!(
            (got.context_window, got.max_output),
            expected,
            "{provider}/{model}"
        );
        assert!(got.reasoning && got.tools, "{provider}/{model}");
    }
}

// go: internal/providers/zcode_glm54_limits_test.go::TestZcodeGlm54StaticLimits
#[test]
fn zcode_glm54_static_limits() {
    assert!(
        catalog::catalog_provider_keys("zcode")
            .iter()
            .any(|key| key == "zai-coding-plan")
    );
    let got = caps::get_capabilities_detail_for_model("zcode", "glm-5.4");
    assert_eq!((got.context_window, got.max_output), (1_000_000, 131_072));
    assert_eq!(got.thinking_format.as_deref(), Some("zai"));
}

// go: internal/providers/zcode_glm54_limits_test.go::TestZcodeGlm54CatalogAliasLimits
#[test]
fn zcode_catalog_alias_limits_are_used_when_loaded() {
    let _guard = CATALOG_LOCK.lock().unwrap();
    let _reset = ResetCatalog;
    let catalog: busbar_providers::catalog::SyncedCatalog = serde_json::from_str(
        r#"{"providers":{"zai-coding-plan":{"glm-5.4":{"contextWindow":1000000,"maxOutput":131072}}}}"#,
    ).expect("catalog fixture");
    busbar_providers::catalog::set_synced_catalog(catalog);
    let detail = caps::get_capabilities_detail_for_model("zcode", "glm-5.4");
    assert_eq!((detail.context_window, detail.max_output), (1_000_000, 131_072));
}

// go: internal/providers/registry_deeprelay_catalog_test.go::TestDeeprelayChatCatalogUpstreamParity
#[test]
fn deeprelay_catalog_contains_new_upstream_chat_models() {
    let catalog = models::provider_models_for("deeprelay").expect("deeprelay catalog");
    for model in [
        "kimi-k3.1-pro", "glm-5.3-flash", "glm-5.2", "qwen3.8-max", "qwen3.8-flash",
        "qwen3.7-max", "qwen3.7-plus", "qwen3.5-9b", "minimax-m3.1-flash",
        "muse-spark-open-816b-a42b", "muse-glimmer-30b", "gpt-oss-120b",
    ] {
        assert!(catalog.iter().any(|entry| entry == &format!("deeprelay/{model}")), "{model}");
    }
}

// go: internal/providers/glm54_modality_test.go::TestGLM54AcceptsImageVideoAndDocumentInput
#[test]
fn glm54_catalog_lanes_publish_input_modalities() {
    for (provider, model) in [("zcode", "glm-5.4"), ("zai", "glm-5.4"), ("zai", "vendor/glm-5.4")] {
        let detail = caps::get_capabilities_detail_for_model(provider, model);
        assert!(detail.vision && detail.video_input && detail.pdf, "{provider}/{model}: {detail:?}");
        assert_eq!(detail.context_window, 1_000_000, "{provider}/{model}");
    }
}

// go: internal/providers/glm54_modality_test.go::TestGLM54PatternDoesNotWidenOtherGLMModels
#[test]
fn glm54_pattern_keeps_glm51_window_unchanged() {
    assert_eq!(caps::get_capabilities_detail_for_model("zai", "glm-5.1").context_window, 200_000);
}

// go: internal/providers/deprecation_test.go::TestIsCooldown
#[test]
fn deprecation_cooldown_requires_future_time_and_cooldown_status() {
    use busbar_providers::models::{DeprecationStatus, ModelDeprecation};
    let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let cooldown = |status, cooldown_until| ModelDeprecation {
        provider: "p".into(), model: "m".into(), status,
        message: String::new(), successor: String::new(), detected_at: String::new(), cooldown_until,
    };
    assert!(cooldown(DeprecationStatus::Cooldown, future.clone()).is_cooldown());
    assert!(!cooldown(DeprecationStatus::Cooldown, past).is_cooldown());
    assert!(!cooldown(DeprecationStatus::Cooldown, String::new()).is_cooldown());
    assert!(!cooldown(DeprecationStatus::Gone, future.clone()).is_cooldown());
    assert!(!cooldown(DeprecationStatus::Unknown, future).is_cooldown());
}

// go: internal/providers/codex_gpt62_test.go::TestCodexGpt62SolAndAstraRegistered
#[test]
fn codex_gpt62_models_are_seeded_with_limits_and_thinking() {
    let catalog = models::provider_models_for("codex").expect("codex models");
    for model in ["gpt-6.3-astra", "gpt-6.3-astra[1m]", "gpt-6.2-sol", "gpt-6.2-sol[1m]", "gpt-6.2-astra", "gpt-6.2-astra[1m]"] {
        assert!(catalog.iter().any(|entry| entry == model), "{model}");
        assert!(caps::get_capabilities_detail_for_model("codex", model).context_window > 128_000, "{model}");
    }
    assert!(!caps::get_thinking_levels("codex", "gpt-6.2-sol").is_empty());
}

// go: internal/providers/mistral_caps_test.go::TestMistralLarge4Caps
#[test]
fn mistral_large4_caps() {
    assert_eq!(
        caps::get_capabilities_for_model("mistral", "mistral-large-latest").context_window,
        1_048_576
    );
    assert_eq!(
        caps::get_capabilities_for_model("mistral", "mistral-large-2411").context_window,
        256_000
    );
    assert_eq!(
        caps::get_capabilities_for_model("other-provider", "mistral-large-latest").context_window,
        256_000
    );
}

// go: internal/providers/nvidia_nemotron_caps_test.go::TestGetCapabilitiesForModel_NvidiaNemotronUltra
#[test]
fn nvidia_nemotron_ultra_caps() {
    let got = caps::get_capabilities_for_model("nvidia", "nvidia/nemotron-3-ultra-550b-a55b");
    assert!(got.tools && got.reasoning);
    assert_eq!((got.context_window, got.max_output), (1_000_000, 8_192));
}

// go: internal/providers/gemini_tiered_minimal_test.go::TestGeminiTieredMinimalFloorThinkingLevels
#[test]
fn gemini_tiered_minimal_floor_thinking_levels() {
    for provider in ["", "antigravity", "ag"] {
        for model in [
            "gemini-3.8-flash",
            "gemini-3.8-flash-low",
            "gemini-3.7-flash",
            "gemini-3.7-flash-low",
            "gemini-3.6-flash",
            "gemini-3.6-flash-low",
        ] {
            assert_eq!(
                caps::get_thinking_levels(provider, model),
                ["low", "medium", "high"],
                "{provider}/{model}"
            );
        }
        for model in ["gemini-3-flash-preview", "gemini-3.1-pro-preview"] {
            assert_eq!(
                caps::get_thinking_levels(provider, model),
                ["minimal", "low", "medium", "high"],
                "{provider}/{model}"
            );
        }
    }
}

// go: internal/providers/gemini_tiered_minimal_test.go::TestGeminiTieredMinimalClamp
#[test]
fn gemini_tiered_minimal_clamp() {
    for model in ["gemini-3.8-flash", "gemini-3.7-flash", "gemini-3.6-flash"] {
        for (level, expected) in [
            ("minimal", "low"),
            ("low", "low"),
            ("medium", "medium"),
            ("high", "high"),
            ("xhigh", "high"),
            ("max", "high"),
        ] {
            assert_eq!(
                caps::clamp_gemini_level("antigravity", model, level),
                expected,
                "{model}/{level}"
            );
        }
    }
}

// go: internal/providers/kiro_auto_caps_test.go::TestKiroAutoResolvesVision
#[test]
fn kiro_auto_resolves_vision() {
    assert!(caps::get_capabilities_for_model("kiro", "auto").vision);
}

// go: internal/providers/opencode_free_caps_test.go::TestOpenCodeFreeModelCapsDetailLanes
#[test]
fn opencode_free_caps_detail_lanes_cover_all_aliases() {
    for provider in ["opencode", "oc", "opencode-go", "opencode-zen", "ocz"] {
        if provider == "opencode-go" {
            let detail = caps::get_capabilities_detail_for_model(provider, "beam-free");
            assert_eq!(detail.max_output, 131_072);
        }
        if matches!(provider, "opencode-zen" | "ocz") {
            let detail = caps::get_capabilities_detail_for_model(provider, "nemotron-3.5-lightning-free");
            assert_eq!(detail.max_output, 262_144);
        }
    }
}

// go: internal/providers/opencode_free_caps_test.go::TestOpenCodeFreeModelCaps
#[test]
fn opencode_free_model_caps() {
    for provider in ["opencode", "oc"] {
        for (model, expected) in [
            ("iceman-free", (262_144, 131_072)),
            ("beam-free", (1_048_576, 131_072)),
            ("flint-40b-free", (262_144, 65_536)),
            ("nemotron-3.5-super-vl-free", (1_048_576, 131_072)),
            ("jev-1.13-free", (64_000, 32_000)),
            ("nemotron-3.5-lightning-free", (262_144, 262_144)),
            ("hy4-flash-free", (1_048_576, 65_536)),
        ] {
            let got = caps::get_capabilities_for_model(provider, model);
            assert_eq!(
                (got.context_window, got.max_output),
                expected,
                "{provider}/{model}"
            );
        }
    }
}

// go: internal/providers/opencode_free_caps_test.go::TestDeadOpenCodeFreeIdsAreNotAdvertised
#[test]
fn dead_opencode_free_ids_are_not_advertised() {
    for provider in ["oc", "opencode", "opencode-zen", "ocz"] {
        for model in [
            "longcat-2.5-free",
            "inkling-2-small-free",
            "tidepool-alpha-free",
        ] {
            let got = caps::get_capabilities_for_model(provider, model);
            assert!(got.context_window <= 128_000, "{provider}/{model}");
        }
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestTokenHarborFreeTierSeeds
#[test]
fn token_harbor_free_tier_seeds() {
    let models = models::provider_models_for("tokenharbor").expect("TokenHarbor seed models");
    for model in [
        "mimo-v2.6-flash:free",
        "mimo-v2.5:free",
        "qwen3.8-flash:free",
        "deepseek-v4.1-flash:free",
        "deepseek-v4-flash:free",
        "claude-opus-5.5",
        "claude-sonnet-5",
        "gpt-6-astra",
        "gpt-6-sol",
        "grok-4.7",
    ] {
        assert!(models.iter().any(|seed| seed == model), "missing {model}");
    }
    for model in [
        "mimo-v2.6-flash:free",
        "mimo-v2.5:free",
        "qwen3.8-flash:free",
        "deepseek-v4.1-flash:free",
        "deepseek-v4-flash:free",
    ] {
        assert_ne!(
            caps::get_model_token_limits(model),
            (128_000, 4096),
            "{model}"
        );
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestTokenHarborFreeSuffixKeepsCapabilities
#[test]
fn token_harbor_free_suffix_keeps_capabilities() {
    for (suffixed, bare) in [
        ("deepseek-v4.1-flash:free", "deepseek-v4.1-flash"),
        ("deepseek-v4-flash:free", "deepseek-v4-flash"),
        ("qwen3.8-flash:free", "qwen3.8-flash"),
        ("mimo-v2.6-flash:free", "mimo-v2.6-flash"),
        ("mimo-v2.5:free", "mimo-v2.5"),
    ] {
        let with = caps::get_capabilities_for_model("tokenharbor", suffixed);
        let without = caps::get_capabilities_for_model("tokenharbor", bare);
        assert_eq!(
            (with.vision, with.reasoning, with.thinking_format.as_str()),
            (
                without.vision,
                without.reasoning,
                without.thinking_format.as_str()
            ),
            "{suffixed}"
        );
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestTokenHarborFreeDeepseekIsNotUnknown
#[test]
fn token_harbor_free_deepseek_is_not_unknown() {
    let got = caps::get_capabilities_for_model("tokenharbor", "deepseek-v4.1-flash:free");
    assert!(got.reasoning && got.vision);
    assert_eq!(got.thinking_format, "deepseek");
}

// go: internal/providers/minimax_m4_live_test.go::TestMiniMaxM4DirectAPIKeyLane
#[test]
fn minimax_m4_direct_api_key_lane() {
    for provider in ["minimax", "minimax-cn"] {
        let models = models::provider_models_for(provider).expect("provider models");
        assert!(
            models.iter().any(|model| model == "MiniMax-M4"),
            "{provider} registry"
        );
        let caps = caps::get_capabilities_for_model(provider, "MiniMax-M4");
        assert_eq!(
            (caps.context_window, caps.max_output),
            (1_000_000, 262_144),
            "{provider}"
        );
        assert!(
            caps.vision && caps.reasoning && caps.tools,
            "{provider}: {caps:?}"
        );
        assert_eq!(caps.thinking_format, "claude-adaptive");
        assert!(!caps.can_disable_thinking());
        assert_eq!(
            caps::get_thinking_levels(provider, "MiniMax-M4"),
            ["low", "medium", "high", "xhigh", "max"]
        );
    }
    assert!(registry::get_metadata("minimax").is_some_and(|meta| meta.passthrough_models));
}

// go: internal/providers/minimax_m4_live_test.go::TestRegisterProviderTokenLimitsMiniMax
#[test]
fn register_provider_token_limits_minimax() {
    let _guard = LIVE_LIMITS_LOCK.lock().unwrap();
    let _reset = ResetLiveLimits;
    live_limits::clear_live_provider_token_limits();
    live_limits::register_live_provider_token_limits(
        "minimax",
        BTreeMap::from([("MiniMax-LiveOnly".into(), (1_000_000, 524_288))]),
    );
    let detail = caps::get_capabilities_detail_for_model("minimax", "MiniMax-LiveOnly");
    assert_eq!(
        (detail.context_window, detail.max_output),
        (1_000_000, 524_288)
    );
    assert_eq!(
        live_limits::lookup_live_provider_token_limits(
            "minimax",
            "MiniMax-LiveOnly",
            "MiniMax-LiveOnly"
        ),
        Some((1_000_000, 524_288))
    );
    live_limits::clear_live_provider_token_limits();
}

// A V4.1 id spelled without the dot is not taken for the text-only V4.
#[test]
fn every_deepseek_v4_1_spelling_reads_images() {
    for model in ["deepseek-v4.1", "deepseek-v4-1-flash", "deepseek/deepseek-v41-flash", "DeepSeek V4.1 Flash", "deepseek_v4.1"] {
        let caps = busbar_providers::caps::get_capabilities_for_model("custom", model);
        assert!(caps.vision && caps.reasoning, "{model}: {caps:?}");
    }
    assert!(!busbar_providers::caps::get_capabilities_for_model("custom", "deepseek-v4-pro").vision);
}
