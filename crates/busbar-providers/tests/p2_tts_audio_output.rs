use busbar_providers::{caps, models};

// go: internal/providers/tts_audio_output_test.go::TestTTSModelsPublishAudioOutput
#[test]
fn tts_models_publish_audio_output() {
    for (provider, model) in [
        ("openai-compatible-chat-studio", "studio/gemini-3.8-flash-tts"),
        ("studio", "gemini-3.8-flash-tts"),
        ("openai-compatible-chat-studio", "gemini-3.8-flash-tts"),
        ("gemini", "gemini-3.8-flash-tts"), ("vertex", "gemini-3.8-flash-tts"),
        ("ag", "gemini-3.8-flash-tts"), ("gemini", "gemini-3.8-flash-lite-tts"),
        ("gemini", "gemini-3.1-flash-tts-preview"),
        ("gemini", "gemini-2.5-flash-preview-tts"),
        ("gemini", "gemini-2.5-pro-preview-tts"),
        ("xiaomi-tokenplan", "mimo-v2-tts"), ("xmtp", "mimo-v2-tts"),
        ("minimax", "speech-2.8-hd"), ("minimax", "speech-2.6-turbo"),
        ("minimax", "speech-01-hd"), ("minimax-cn", "speech-2.8-turbo"),
        ("selfhosted-tts", "kokoro"), ("nvidia", "fastpitch"), ("nvidia", "tacotron2"),
    ] {
        assert!(caps::get_capabilities_detail_for_model(provider, model).audio_output, "{provider}/{model}");
    }
}

// go: internal/providers/tts_audio_output_test.go::TestStudioTTSPublishesAudioOutput
#[test]
fn studio_tts_only_sets_audio_output() {
    let detail = caps::get_capabilities_detail_for_model("openai-compatible-chat-studio", "studio/gemini-3.8-flash-tts");
    assert!(detail.audio_output);
    assert!(!detail.image_output);
    assert_eq!(models::provider_model_kind("openai-compatible-chat-studio", "studio/gemini-3.8-flash-tts"), None);
    assert!(caps::looks_like_tts_model("studio/gemini-3.8-flash-tts"));
}

// go: internal/providers/tts_audio_output_test.go::TestTTSNameSignalIsTheOnlySourceForUnclassifiedPairs
#[test]
fn name_signal_reaches_unclassified_tts() {
    assert!(caps::looks_like_tts_model("mimo-v2-tts"));
    assert_eq!(models::provider_model_kind("xiaomi-tokenplan", "mimo-v2-tts"), None);
}

// go: internal/providers/tts_audio_output_test.go::TestTTSArchitectureNamedPairsHaveBothSources
#[test]
fn architecture_named_tts_models_have_registry_and_name_sources() {
    for (provider, model) in [
        ("minimax", "speech-2.8-hd"), ("minimax", "speech-2.6-turbo"),
        ("minimax", "speech-01-hd"), ("minimax-cn", "speech-2.8-turbo"),
        ("selfhosted-tts", "kokoro"), ("nvidia", "fastpitch"), ("nvidia", "tacotron2"),
    ] {
        assert_eq!(models::provider_model_kind(provider, model), Some("tts"), "{provider}/{model}");
        assert!(caps::looks_like_tts_model(model), "{model}");
    }
}

// go: internal/providers/tts_audio_output_test.go::TestRegistryClassifiedTTSPairsAllPublishAudioOutput
#[test]
fn every_catalogued_tts_model_publishes_audio_output() {
    let catalogs = models::provider_model_entries().collect::<Vec<_>>();
    let mut checked = 0;
    for (provider, catalog) in catalogs {
        for model in catalog {
            if models::provider_model_kind(provider, model) == Some("tts") {
                checked += 1;
                assert!(caps::get_capabilities_detail_for_model(provider, model).audio_output, "{provider}/{model}");
            }
        }
    }
    assert!(checked >= 34, "only {checked} catalogued TTS pairs");
}

// go: internal/providers/tts_audio_output_test.go::TestTTSRuleLeavesChatModelsAlone
#[test]
fn tts_rule_leaves_chat_models_and_tools_alone() {
    for (provider, model) in [
        ("gemini", "gemini-3.8-flash"), ("gemini", "gemini-4-argon"),
        ("gemini", "gemini-3.1-pro-preview"), ("gemini", "gemini-omni-1.2-flash"),
        ("openai", "gpt-4o"), ("mimo", "mimo-v2.5-pro"), ("mimo", "mimo-v2-omni"),
        ("hc", "stepaudio-2.5-chat"), ("hc", "stepaudio-2.5-realtime"),
    ] {
        let found = caps::get_capabilities_for_model(provider, model);
        assert!(!found.audio_output, "{provider}/{model}");
        assert!(found.tools, "{provider}/{model}");
    }
}

// go: internal/providers/tts_audio_output_test.go::TestTTSRuleDoesNotClaimSpeechToText
#[test]
fn tts_rule_does_not_claim_speech_recognition() {
    for (provider, model) in [
        ("openai", "whisper-1"), ("hc", "stepaudio-2.5-asr"),
        ("assemblyai", "universal-3-pro"),
        ("gemini", "gemini-2.5-flash-native-audio-preview-09-17"),
    ] {
        assert!(!caps::get_capabilities_for_model(provider, model).audio_output, "{provider}/{model}");
    }
    for model in ["speech-to-text", "speech_to_text", "speech-to-text-v2", "whisper-large-v3", "stt-1", "asr-pro", "voice-recognition", "transcribe-v1", "transcription-preview"] {
        assert!(!caps::looks_like_tts_model(model), "{model}");
    }
    for model in ["gemini-3.8-flash-tts", "studio/gemini-3.8-flash-tts", "tts-1", "speech-2.8-hd", "kokoro", "fastpitch", "tacotron2"] {
        assert!(caps::looks_like_tts_model(model), "{model}");
    }
}

// go: internal/providers/tts_audio_output_test.go::TestTTSRuleKeepsUpstreamThinkingLevels
#[test]
fn tts_rule_preserves_thinking_capabilities() {
    for (provider, model, format) in [
        ("gemini", "gemini-3.1-flash-tts-preview", "gemini-level"),
        ("gemini", "gemini-2.5-flash-preview-tts", "gemini-budget"),
        ("gemini", "gemini-2.5-pro-preview-tts", "gemini-budget"),
        ("mimo", "mimo-v2.5-tts", "deepseek"),
    ] {
        let found = caps::get_capabilities_for_model(provider, model);
        assert!(found.audio_output, "{provider}/{model}");
        assert!(found.reasoning, "{provider}/{model}");
        assert_eq!(found.thinking_format, format, "{provider}/{model}");
        assert!(!caps::get_thinking_levels(provider, model).is_empty(), "{provider}/{model}");
    }
}

