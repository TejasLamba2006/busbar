use busbar_providers::caps;
use busbar_providers::models;

// go: internal/providers/capabilities_commandcode_go_test.go::TestGetCapabilitiesDetailForModel_CommandCodeGo
#[test]
fn go_commandcode_go_capabilities() {
    for (provider, model, vision) in [
        ("commandcode-go", "deepseek/deepseek-v4-pro", false),
        ("commandcode-go", "moonshotai/Kimi-K2.7-Code", true),
        ("cmc-go", "deepseek/deepseek-v4-pro", false),
    ] {
        let detail = caps::get_capabilities_detail_for_model(provider, model);
        assert_eq!(detail.vision, vision, "{provider}/{model} vision");
        assert!(detail.reasoning, "{provider}/{model} reasoning");
        assert_eq!(detail.thinking_format.as_deref(), Some("commandcode"));
        assert_eq!(
            (detail.context_window, detail.max_output),
            (1_000_000, 200_000)
        );
    }
}

// go: internal/providers/capabilities_commandcode_go_test.go::TestIsCommandCodeGoProvider
#[test]
fn go_is_commandcode_go_provider() {
    for (provider, expected) in [
        ("commandcode-go", true),
        ("cmc-go", true),
        (" CMC-GO ", true),
        ("commandcode", false),
        ("cmc", false),
        ("commandcode-goat", false),
        ("cmc-goat", false),
        ("", false),
    ] {
        assert_eq!(
            models::is_commandcode_go_provider(provider),
            expected,
            "{provider:?}"
        );
    }
}
