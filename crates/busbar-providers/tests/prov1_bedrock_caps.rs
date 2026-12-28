use busbar_providers::caps;

// go: internal/providers/capabilities_bedrock_test.go::TestGetCapabilitiesForModel_BedrockNormalization
#[test]
fn go_bedrock_capability_normalization() {
    for (model, format, can_disable, context_window, max_output) in [
        (
            "us.anthropic.claude-opus-4-7",
            "claude-adaptive",
            None,
            0,
            0,
        ),
        (
            "us.anthropic.claude-opus-4-8",
            "claude-adaptive",
            None,
            0,
            0,
        ),
        (
            "us.anthropic.claude-fable-5-1",
            "claude-adaptive",
            Some(false),
            1_000_000,
            128_000,
        ),
        (
            "us.anthropic.claude-mythos-5-1",
            "claude-adaptive",
            Some(false),
            0,
            0,
        ),
        (
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "claude-budget",
            None,
            0,
            0,
        ),
    ] {
        let caps = caps::get_capabilities_for_model("bedrock", model);
        assert_eq!(caps.thinking_format, format, "{model} thinking format");
        if let Some(want) = can_disable {
            assert_eq!(
                caps.thinking_can_disable,
                Some(want),
                "{model} thinkingCanDisable"
            );
        }
        if context_window != 0 {
            assert_eq!(caps.context_window, context_window, "{model} contextWindow");
        }
        if max_output != 0 {
            assert_eq!(caps.max_output, max_output, "{model} maxOutput");
        }
    }
}
