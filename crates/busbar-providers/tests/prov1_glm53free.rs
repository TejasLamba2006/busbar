use busbar_providers::caps;

// go: internal/providers/capabilities_glm53free_test.go::TestGLM53FlashFreeOpenAIThinking
#[test]
fn go_glm53_flash_free_openai_thinking() {
    for provider in ["opencode", "opencode-zen"] {
        let got = caps::get_capabilities_for_model(provider, "glm-5.3-flash-free");
        assert_eq!(got.thinking_format, "openai", "{provider}");
        assert_eq!(got.thinking_can_disable, Some(false), "{provider}");
        assert!(got.vision && got.pdf, "{provider}");
        let levels = caps::get_thinking_levels(provider, "glm-5.3-flash-free");
        assert!(levels.contains(&"high"), "{provider}: {levels:?}");
        assert!(
            !levels.contains(&"none") && !levels.contains(&"thinking"),
            "{provider}: {levels:?}"
        );
    }
}

// go: internal/providers/capabilities_glm53free_test.go::TestGLM53FlashZaiUnchanged
#[test]
fn go_glm53_flash_zai_unchanged() {
    assert_eq!(
        caps::get_capabilities_for_model("glm", "glm-5.3-flash").thinking_format,
        "zai"
    );
}

// go: internal/providers/capabilities_glm53free_test.go::TestGLM52EffortSupported
#[test]
fn go_glm52_effort_supported() {
    assert!(caps::get_capabilities_for_model("glm", "glm-5.2").thinking_effort_supported);
}
