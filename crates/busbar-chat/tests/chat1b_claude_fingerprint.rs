use busbar_chat::lanes::claude_version;

// go: internal/handlers/chat/claude_fingerprint_test.go::TestClaudeEntrypointConstant
#[test]
fn claude_cli_version_selection_is_strict() {
    assert_eq!(claude_version::select_version(None, None, None), "2.1.337");
    assert_eq!(
        claude_version::select_version(Some("2.1.500"), Some("2.1.600"), Some("2.1.700")),
        "2.1.500"
    );
    assert_eq!(
        claude_version::select_version(None, Some("2.1.600"), Some("2.1.700")),
        "2.1.600"
    );
    assert_eq!(
        claude_version::compare_versions("2.10.0", "2.9.99"),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        claude_version::compare_versions("bad", "1.0.0"),
        std::cmp::Ordering::Less
    );
}
