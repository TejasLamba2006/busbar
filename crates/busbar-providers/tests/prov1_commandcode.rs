use busbar_providers::caps;

// go: internal/providers/capabilities_commandcode_test.go::TestGetCapabilitiesDetailForModel_CommandCode
#[test]
fn go_commandcode_capability_detail() {
    for (provider, model, vision) in [
        ("commandcode", "deepseek/deepseek-v4-pro", false),
        ("commandcode", "zai-org/GLM-5.2", false),
        ("commandcode", "nvidia/nemotron-3-ultra-550b-a55b", false),
        ("commandcode", "moonshotai/Kimi-K2.7-Code", true),
        ("commandcode", "MiniMaxAI/MiniMax-M3", true),
        ("cmc", "stepfun/Step-3.7-Flash", true),
    ] {
        let detail = caps::get_capabilities_detail_for_model(provider, model);
        assert_eq!(detail.vision, vision, "{provider}/{model} vision");
        assert!(detail.reasoning, "{provider}/{model} reasoning");
        assert_eq!(detail.thinking_format.as_deref(), Some("commandcode"));
        assert!(detail.thinking_effort_supported);
        assert!(detail.thinking_can_disable);
        assert_eq!(
            (detail.context_window, detail.max_output),
            (1_000_000, 200_000)
        );
    }
}

// go: internal/providers/capabilities_commandcode_test.go::TestIsCommandCodeTextOnly
#[test]
fn go_is_commandcode_text_only() {
    for (model, expected) in [
        ("deepseek/deepseek-v4-pro", true),
        ("DEEPSEEK/DeepSeek-V4-Pro", true),
        ("deepseek-v4-pro", true),
        ("vendor/nested/deepseek-v4-pro", true),
        ("nvidia/nemotron-3-ultra-550b-a55b", true),
        ("moonshotai/Kimi-K2.7-Code", false),
        ("MiniMaxAI/MiniMax-M3", false),
        ("", false),
    ] {
        let got = caps::get_capabilities_for_model("commandcode", model);
        if model.is_empty() {
            assert!(!got.vision, "empty model");
        } else {
            assert_eq!(got.vision, !expected, "{model:?}");
        }
    }
}
