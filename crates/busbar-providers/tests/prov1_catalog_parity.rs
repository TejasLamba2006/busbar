use busbar_providers::{caps, models};

// go: internal/providers/model_formats_test.go::TestGetModelFormats_OpenCodeZenLanes
#[test]
fn opencode_zen_model_formats() {
    for (model, target) in [
        ("claude-sonnet-4-6", models::WireFormat::Claude),
        ("qwen3.6-plus", models::WireFormat::Claude),
        ("union-alpha", models::WireFormat::Claude),
        ("muse-spark-1.3", models::WireFormat::OpenAiResponses),
        (
            "muse-spark-1.3-contributor-free",
            models::WireFormat::OpenAiResponses,
        ),
        ("gpt-5.4", models::WireFormat::OpenAiResponses),
        ("grok-4.6", models::WireFormat::OpenAiResponses),
        ("deepseek-v4-pro", models::WireFormat::OpenAi),
        ("gemini-3.6-flash", models::WireFormat::OpenAi),
        ("muse-spark-1.3(high)", models::WireFormat::OpenAiResponses),
        ("gpt-9.9-imaginary", models::WireFormat::OpenAiResponses),
        ("deepseek-v4-flash-vision-exp", models::WireFormat::OpenAi),
        ("brand-new-zen-model", models::WireFormat::OpenAi),
        (
            "muse-spark-1.2-contributor-free",
            models::WireFormat::OpenAiResponses,
        ),
        ("muse-ember-1.0", models::WireFormat::OpenAiResponses),
        ("muse-wonder-1.0", models::WireFormat::OpenAiResponses),
    ] {
        let formats =
            models::get_model_formats("opencode-zen", model).expect("zen transport declared");
        assert_eq!(formats.target_format, target, "{model}");
        assert!(formats.supports_format(target), "{model}");
    }
    assert!(models::get_model_formats("openai", "gpt-5.4").is_none());
}

// go: internal/providers/model_formats_test.go::TestGetModelFormats_CuratedDeepSeekIsChatOnly
#[test]
fn curated_deepseek_chat_format() {
    let curated = models::get_model_formats("ocz", "deepseek-v4-pro").expect("format");
    assert!(!curated.supports_format(models::WireFormat::Claude));
    let fallback =
        models::get_model_formats("ocz", "deepseek-v4-pro-xlarge").expect("family fallback");
    assert!(fallback.supports_format(models::WireFormat::Claude));
}

// go: internal/providers/model_formats_test.go::TestGetModelFormats_KimiDeclaresResponsesLane
#[test]
fn kimi_declares_responses_lane() {
    for (provider, model) in [
        ("kimi", "kimi-k3"),
        ("kimi", "k3"),
        ("kimi", "kimi-k2.5"),
        ("kimi", "kimi-k2.5-thinking(max)"),
        ("kimi-coding", "kimi-for-coding"),
    ] {
        let formats = models::get_model_formats(provider, model).expect("format");
        assert_eq!(
            formats.target_format,
            models::WireFormat::OpenAiResponses,
            "{provider}/{model}"
        );
        assert!(formats.supports_format(models::WireFormat::OpenAiResponses));
        assert!(formats.supports_format(models::WireFormat::OpenAi));
    }
}

// go: internal/providers/model_formats_test.go::TestGetModelFormats_OpenCodeGoLanes
#[test]
fn opencode_go_model_formats() {
    for model in ["kimi-k3.1-pro", "minimax-m4", "glm-5.3"] {
        assert!(
            models::get_model_formats("opencode-go", model).is_some(),
            "{model}"
        );
    }
}

// go: internal/providers/model_formats_test.go::TestGetModelFormats_SubqSavantIsResponsesOnly
#[test]
fn subq_savant_responses_only() {
    let go = models::get_model_formats("opencode-go", "subq-savant-1.4-free").expect("format");
    assert_eq!(go.target_format, models::WireFormat::OpenAiResponses);
    assert_eq!(go.supported_formats, [models::WireFormat::OpenAiResponses]);
    let zen = models::get_model_formats("opencode-zen", "subq-savant-1.4-free").expect("format");
    assert_eq!(zen.target_format, models::WireFormat::OpenAiResponses);
    assert_eq!(zen.supported_formats, [models::WireFormat::OpenAiResponses]);
}

// go: internal/providers/model_formats_test.go::TestGetModelFormats_MuseEmberWonderAreResponsesOnly
#[test]
fn muse_ember_wonder_responses_only() {
    for model in ["muse-ember-1.1", "muse-wonder-1.0"] {
        let formats = models::get_model_formats("opencode-zen", model).expect("format");
        assert_eq!(
            formats.target_format,
            models::WireFormat::OpenAiResponses,
            "{model}"
        );
        assert_eq!(
            formats.supported_formats,
            [models::WireFormat::OpenAiResponses],
            "{model}"
        );
    }
}

// go: internal/providers/model_formats_test.go::TestGetModelFormats_DynamicDeclarationWins
#[test]
fn dynamic_model_format_declaration_wins() {
    use std::collections::BTreeMap;
    models::set_dynamic_model_formats(
        "opencode",
        BTreeMap::from([
            (
                "brand-new-responses-id".into(),
                models::ModelFormats {
                    target_format: models::WireFormat::OpenAiResponses,
                    supported_formats: vec![models::WireFormat::OpenAiResponses],
                },
            ),
            (
                "big-pickle".into(),
                models::ModelFormats {
                    target_format: models::WireFormat::OpenAiResponses,
                    supported_formats: vec![models::WireFormat::OpenAiResponses],
                },
            ),
        ]),
    );
    let new =
        models::get_model_formats("opencode", "brand-new-responses-id").expect("dynamic format");
    assert_eq!(new.target_format, models::WireFormat::OpenAiResponses);
    assert!(!new.supports_format(models::WireFormat::OpenAi));
    let static_override = models::get_model_formats("oc", "big-pickle").expect("dynamic override");
    assert_eq!(
        static_override.target_format,
        models::WireFormat::OpenAiResponses
    );
    models::clear_dynamic_model_formats("opencode");
    assert_eq!(
        models::get_model_formats("opencode", "big-pickle")
            .unwrap()
            .target_format,
        models::WireFormat::OpenAi
    );
}

// go: internal/providers/model_formats_test.go::TestIsOpencodeFreeTierModel
#[test]
fn is_opencode_free_tier_model() {
    for (provider, model, expected) in [
        ("opencode", "big-pickle", false),
        ("opencode-zen", "big-pickle", false),
        ("opencode-go", "big-pickle", false),
        ("antigravity", "big-pickle", false),
        ("ocz", "big-pickle", false),
        ("openai", "big-pickle", false),
        ("antigravity", "longcat-2.5-preview-free", false),
        ("opencode", "longcat-2.5-preview-free", true),
        ("opencode-zen", "longcat-2.5-preview-free", true),
        ("opencode-go", "longcat-2.5-preview-free", true),
        ("oc", "longcat-2.5-preview-free", true),
        ("ocz", "longcat-2.5-preview-free", true),
        ("openai", "longcat-2.5-preview-free", false),
        ("opencode-zen", "deepseek-v4-flash-free", true),
        ("opencode-go", "space-bunny-free", true),
        ("opencode", "gpt-5", false),
        ("opencode-zen", "deepseek-v4-pro", false),
        ("antigravity", "claude-sonnet-4-6", false),
    ] {
        assert_eq!(
            models::is_opencode_free_tier_model(provider, model),
            expected,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/model_formats_test.go::TestGetModelFormats_MuseEmberWonderAreResponsesOnly
#[test]
fn muse_ember_wonder_model_formats() {
    for provider in ["ocz", "opencode-zen"] {
        let formats = models::get_model_formats(provider, "muse-ember-1.1-free").expect("format");
        assert_eq!(
            formats.target_format,
            models::WireFormat::OpenAiResponses,
            "{provider}"
        );
        assert!(formats.supports_format(models::WireFormat::OpenAiResponses));
        assert!(!formats.supports_format(models::WireFormat::OpenAi));
    }
    assert_eq!(
        models::get_model_formats("ocz", "muse-ember-1.2-free")
            .unwrap()
            .target_format,
        models::WireFormat::OpenAiResponses
    );
    let wonder = models::get_model_formats("ocz", "muse-wonder-1.0").unwrap();
    assert_eq!(wonder.target_format, models::WireFormat::OpenAiResponses);
    assert!(!wonder.supports_format(models::WireFormat::OpenAi));
}

// go: internal/providers/model_formats_test.go::TestGetModelFormats_SubqSavantIsResponsesOnly
#[test]
fn subq_savant_future_family_fallback() {
    let formats =
        models::get_model_formats("ocg", "subq-savant-1.5-free").expect("family fallback");
    assert_eq!(formats.target_format, models::WireFormat::OpenAiResponses);
}

// go: internal/providers/opendesign_test.go::TestGetOpenDesignLane
#[test]
fn opendesign_model_lanes_match_upstream() {
    for (model, expected) in [
        ("claude-haiku-5.5", models::WireFormat::OpenAiResponses),
        ("deepseek-v4-pro", models::WireFormat::OpenAiResponses),
        ("glm-5.3-flash", models::WireFormat::Claude),
        ("deepseek-v4-flash", models::WireFormat::OpenAi),
        ("kimi-k2.7-code", models::WireFormat::OpenAi),
    ] {
        assert_eq!(models::get_model_formats("opendesign", model).map_or(models::WireFormat::OpenAi, |formats| formats.target_format), expected, "{model}");
    }
}

// go: internal/providers/opendesign_test.go::TestOpenDesignAlias
#[test]
fn opendesign_alias_resolves() {
    assert_eq!(busbar_providers::registry::resolve_alias("od"), "opendesign");
}

// go: internal/providers/ollama_local_phonon_test.go::TestOllamaLocalPhononClassifiedAsTTS
#[test]
fn ollama_phonon_family_is_tts_with_audio_output() {
    let phonon_models = ["phonon:latest", "phonon", "phonon:multilingual", "phonon:40m-multilingual", "phonon:en", "phonon:31m-en", "phonon:40m-en", "phonon:de", "phonon:40m-de", "phonon:es", "phonon:40m-es", "phonon:fr", "phonon:40m-fr", "phonon:pt", "phonon:40m-pt"];
    let catalog = models::provider_models_for("ollama-local").expect("ollama-local catalog");
    assert!(catalog.len() >= phonon_models.len());
    for model in phonon_models {
        assert_eq!(models::provider_model_kind("ollama-local", model), Some("tts"), "{model}");
        assert!(caps::get_capabilities_for_model("ollama-local", model).audio_output, "{model}");
    }
}

// go: internal/providers/ollama_local_phonon_test.go::TestOllamaLocalPhononTTSURLDefault
#[test]
fn ollama_default_tts_url_matches_upstream() {
    assert_eq!(busbar_providers::registry::get("ollama-local").and_then(|config| config.tts_url), Some("http://localhost:11434/v1/audio/speech"));
}

// go: internal/providers/ollama_local_phonon_test.go::TestOllamaLocalPhononBareIDKind
#[test]
fn ollama_phonon_bare_id_is_tts() {
    assert_eq!(models::provider_model_kind("ollama-local", "phonon"), Some("tts"));
    assert!(caps::get_capabilities_for_model("ollama-local", "phonon").audio_output);
}
