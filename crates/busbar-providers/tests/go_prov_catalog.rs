use busbar_providers::{caps, catalog, models, registry};

// go: internal/providers/catalog_sweep_test.go::TestCatalogSweepNoFloorWhereSourceExists
#[test]
fn catalog_sweep_no_floor_where_source_exists() {
    for (provider, model, window) in [
        ("api-airforce", "gpt-oss-120b", 131_072),
        ("api-airforce", "gpt-oss-20b", 131_072),
        ("ollama", "gpt-oss:120b", 131_072),
        ("ark", "Doubao-Seed-2.0-pro", 256_000),
        ("ark", "Doubao-Seed-2.0-Code", 262_144),
        ("byteplus", "seed-2-0-pro", 256_000),
        ("byteplus", "seed-2-0-lite-260228", 256_000),
        ("sumopod", "seed-2-0-pro", 256_000),
        ("hyperbolic", "meta-llama/Llama-3.3-70B-Instruct", 131_072),
        ("hyperbolic", "meta-llama/Llama-3.2-3B-Instruct", 131_072),
        ("nebius", "meta-llama/Llama-3.3-70B-Instruct", 128_000),
        (
            "fireworks",
            "accounts/fireworks/models/llama-v3p3-70b-instruct",
            128_000,
        ),
        ("cerebras", "llama-3.3-70b", 128_000),
        ("openadapter", "meta-llama/llama-3.3-70b-instruct", 128_000),
        ("kenari", "llama-3-3-70b-instruct:free", 128_000),
        ("bazaarlink", "nemotron-3-super-120b-a12b", 262_144),
        (
            "synthetic",
            "hf:nvidia/NVIDIA-Nemotron-3-Super-120B-A12B-NVFP4",
            262_144,
        ),
        ("kenari", "nemotron-3-5-super-vl:free", 1_000_000),
        ("kimchi", "nemotron-3-ultra-fp4", 1_000_000),
        ("kenari", "dots-3-note-preview:free", 512_000),
        ("cursor", "claude-4.5-sonnet", 200_000),
        ("cursor", "claude-4.5-opus", 200_000),
        ("cursor", "claude-4.6-opus-max", 1_000_000),
        ("cursor", "claude-4.6-sonnet-medium-thinking", 1_000_000),
        ("perplexity-agent", "anthropic/claude-sonnet-4-6", 1_000_000),
        ("muse", "muse-spark-1.3-contributor", 1_048_576),
        ("muse", "muse-spark-1.2-contributor", 1_048_576),
        ("hcnsec", "DeepSeek-V4-Pro", 1_000_000),
        ("hcnsec", "MiniMax-M3.1-Flash", 1_000_000),
        ("hcnsec", "MiMo-V2.6-Flash", 1_048_576),
        ("hcnsec", "sensenova-6.8-flash-lite", 1_000_000),
        ("mistral", "pixtral-12b-2409", 128_000),
        (
            "cloudflare-ai",
            "@cf/meta/llama-3.1-8b-instruct-fp8-fast",
            32_000,
        ),
        (
            "cloudflare-ai",
            "@cf/meta/llama-3.1-70b-instruct-fp8-fast",
            32_000,
        ),
        ("autoclaw", "zai_auto", 1_000_000),
        ("autoclaw", "zai_auto-fast", 1_000_000),
        ("autoclaw", "zai_glm-x-preview", 1_000_000),
        ("autoclaw", "zaicoding_glm-5.3", 1_000_000),
        ("autoclaw", "zai_glm-5.3-flash", 1_000_000),
        ("autoclaw", "zai_glm-5.3-flashx-legal", 1_000_000),
        ("nvidia", "z-ai/glm-5.2", 1_000_000),
        ("tokenrouter", "z-ai/glm-5.2", 1_000_000),
        ("freebuff", "z-ai/glm-5.2", 1_000_000),
    ] {
        assert_eq!(
            caps::get_capabilities_detail_for_model(provider, model).context_window,
            window,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/catalog_sweep_test.go::TestCatalogLookupProviderAliases
#[test]
fn catalog_lookup_provider_aliases() {
    assert_eq!(
        catalog::catalog_base_id("hf:openai/gpt-oss-120b"),
        "gpt-oss-120b"
    );
    for (provider, key) in [
        ("together", "togetherai"),
        ("github", "github-copilot"),
        ("kilo-gateway", "kilo"),
        ("codex", "openai"),
    ] {
        assert!(
            catalog::catalog_provider_keys(provider)
                .iter()
                .any(|v| v == key),
            "{provider} keys: {:?}",
            catalog::catalog_provider_keys(provider)
        );
    }
}

// go: internal/providers/catalog_sweep_test.go::TestMiniMaxCNCarriesM31Flash
#[test]
fn minimax_cn_carries_m31_flash() {
    let model = "MiniMax-M3.1-Flash";
    assert!(
        models::provider_models_for("minimax")
            .unwrap()
            .iter()
            .any(|id| id == model)
    );
    assert!(
        models::provider_models_for("minimax-cn")
            .unwrap()
            .iter()
            .any(|id| id == model)
    );
    for provider in ["minimax", "minimax-cn"] {
        assert_eq!(
            caps::get_capabilities_detail_for_model(provider, model).context_window,
            1_000_000
        );
    }
}

// go: internal/providers/catalog_sweep_test.go::TestCursorCatalogCarriesGrokFamily
#[test]
fn cursor_catalog_carries_grok_family() {
    let catalog = models::provider_models_for("cursor").unwrap();
    for model in [
        "grok-4.7",
        "grok-4.6",
        "grok-4.5",
        "grok-4",
        "grok-3",
        "grok-composer-2.5",
        "grok-composer-2",
    ] {
        assert!(catalog.iter().any(|id| id == model), "missing {model}");
    }
    for model in ["grok-4.7", "grok-4.6", "grok-4.5", "grok-4"] {
        assert!(
            caps::get_capabilities_detail_for_model("cursor", model).context_window >= 256_000,
            "{model}"
        );
    }
}

// go: internal/providers/catalog_sweep_test.go::TestCommandcodeCatalogCarriesFableAndCarbon
#[test]
fn commandcode_catalog_carries_fable_and_carbon() {
    for model in ["google/gemini-4-carbon", "claude-fable-5-2"] {
        assert!(
            models::provider_models_for("cmc")
                .unwrap()
                .iter()
                .any(|id| id == model),
            "missing {model}"
        );
        assert_eq!(
            caps::get_capabilities_detail_for_model("cmc", model).context_window,
            1_000_000
        );
    }
}

// go: internal/providers/catalog_sweep_test.go::TestNvidiaCatalogCarriesChatIds
#[test]
fn nvidia_catalog_carries_chat_ids() {
    for (model, context, output) in [
        ("nvidia/nemotron-3.5-lightning-30b-a3b", 128_000, 8_192),
        ("nvidia/nemotron-3.5-bolt-e4b", 128_000, 8_192),
        (
            "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning",
            128_000,
            8_192,
        ),
        ("poolside/laguna-xs-2.1", 200_000, 32_000),
        ("meta/llama-guard-4-12b", 128_000, 4_096),
        ("nvidia/riva-translate-4b-instruct-v2", 128_000, 4_096),
        ("meta/llama-3.3-70b-instruct", 128_000, 4_096),
    ] {
        assert!(
            models::provider_models_for("nvidia")
                .unwrap()
                .iter()
                .any(|id| id == model),
            "missing {model}"
        );
        let got = caps::get_capabilities_detail_for_model("nvidia", model);
        assert_eq!(
            (got.context_window, got.max_output),
            (context, output),
            "{model}"
        );
    }
}

// go: internal/providers/catalog_sweep_test.go::TestOpenRouterTTSSpeechLane
#[test]
fn openrouter_tts_speech_lane() {
    assert_eq!(
        registry::get("openrouter").unwrap().tts_url,
        Some("https://openrouter.ai/api/v1/audio/speech")
    );
    for model in ["elevenlabs/eleven-v4-turbo", "fish-audio/drama-3"] {
        assert!(
            models::provider_models_for("openrouter")
                .unwrap()
                .iter()
                .any(|id| id == model)
        );
        assert_eq!(
            models::provider_model_kind("openrouter", model),
            Some("tts")
        );
    }
}

// go: internal/providers/catalog_sweep_test.go::TestXiaomiMimoCatalogCarriesV26
#[test]
fn xiaomi_mimo_catalog_carries_v26() {
    for model in [
        "mimo-v2.6-pro",
        "mimo-v2.6-flash",
        "mimo-v2.6-pro-ultraspeed",
    ] {
        assert!(
            models::provider_models_for("xiaomi-mimo")
                .unwrap()
                .iter()
                .any(|id| id == model),
            "missing {model}"
        );
        assert_eq!(
            caps::get_capabilities_detail_for_model("xiaomi-mimo", model).context_window,
            1_048_576
        );
    }
}

// go: internal/providers/catalog_sweep_test.go::TestOllamaLocalCatalogCarriesClef
#[test]
fn ollama_local_catalog_carries_clef() {
    for model in ["clef", "clef-flash"] {
        assert!(
            models::provider_models_for("ollama-local")
                .unwrap()
                .iter()
                .any(|id| id == model)
        );
        assert_eq!(
            models::provider_model_kind("ollama-local", model),
            Some("systemone")
        );
    }
}

// go: internal/providers/catalog_sweep_test.go::TestGeminiWebCatalogCarriesImage
#[test]
fn gemini_web_catalog_carries_image() {
    assert!(
        models::provider_models_for("gemini-web")
            .unwrap()
            .iter()
            .any(|id| id == "gemini-image")
    );
    assert_eq!(
        models::provider_model_kind("gemini-web", "gemini-image"),
        Some("image")
    );
    let got = caps::get_capabilities_detail_for_model("gemini-web", "gemini-image");
    assert_eq!(got.context_window, 1_048_576);
    assert!(got.image_output);
}
