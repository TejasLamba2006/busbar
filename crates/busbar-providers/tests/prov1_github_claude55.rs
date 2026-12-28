use busbar_providers::caps;

// go: internal/providers/capabilities_github_claude55_test.go::TestGithubClaude55DottedCapabilities
#[test]
fn go_github_claude55_dotted_capabilities() {
    let opus = caps::get_capabilities_for_model("github", "claude-opus-5.5");
    assert_eq!(opus.thinking_format, "claude-adaptive");
    assert_eq!(opus.thinking_can_disable, Some(false));
    assert_eq!(opus.forced_tool_choice, Some(false));
    assert!(opus.thinking_off_type.is_empty());
    assert_eq!((opus.context_window, opus.max_output), (1_000_000, 128_000));
    assert!(opus.pdf);

    let sonnet = caps::get_capabilities_for_model("github", "claude-sonnet-5.5");
    assert_eq!(sonnet.thinking_format, "claude-adaptive");
    assert_eq!(sonnet.thinking_can_disable, None);
    assert_eq!(sonnet.forced_tool_choice, Some(false));
    assert_eq!(sonnet.thinking_off_type, "between_tools");

    let haiku = caps::get_capabilities_for_model("github", "claude-haiku-5.5");
    assert_eq!(haiku.thinking_format, "claude-adaptive");
    assert_eq!(haiku.thinking_can_disable, None);
    assert_eq!(haiku.forced_tool_choice, None);

    let levels = caps::get_thinking_levels("github", "claude-opus-5.5");
    assert!(!levels.contains(&"none"), "{levels:?}");
}
