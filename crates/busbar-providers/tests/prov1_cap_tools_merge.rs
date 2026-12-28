use busbar_providers::caps;

// go: internal/providers/capabilities_tools_merge_test.go::TestCapabilityOverlayOmittedToolsKeepsDefault
#[test]
fn capability_overlay_omitted_tools_keeps_default() {
    for (provider, model) in [
        ("", "big-pickle"),
        ("", "space-bunny-free"),
        ("", "sensenova-6.8-flash"),
        ("groq", "big-pickle"),
    ] {
        assert!(
            caps::get_capabilities_for_model(provider, model).tools,
            "{provider}/{model}"
        );
    }
}

// go: internal/providers/capabilities_tools_merge_test.go::TestCapabilityOverlayExplicitToolsVerdict
#[test]
fn capability_overlay_explicit_tools_verdict() {
    for (provider, model, expected) in [
        ("", "gpt-image-1", false),
        ("openai", "gpt-image-1", false),
        ("codex", "gpt-image-1.5", true),
    ] {
        assert_eq!(
            caps::get_capabilities_for_model(provider, model).tools,
            expected,
            "{provider}/{model}"
        );
        assert_eq!(
            caps::get_capabilities_detail_for_model(provider, model).tools,
            expected,
            "detail {provider}/{model}"
        );
    }
}
