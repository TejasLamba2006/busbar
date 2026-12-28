use busbar_chat::lanes::{claude, claude_version};

// go: internal/handlers/chat/claude_fingerprint_test.go::TestDefaultClaudeCLIVersion
#[test]
fn default_claude_cli_version_matches_upstream() {
    assert_eq!(claude_version::DEFAULT_CLI_VERSION, "2.1.337");
}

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

// go: internal/handlers/chat/claude_compact_test.go::TestClaudeCompactModel_OnlyMarkedTriggersOverride
#[test]
fn compact_route_model_is_only_returned_for_compaction_class() {
    assert_eq!(
        claude::compact_model("groq/llama", "auto", "compaction"),
        Some("groq/llama".into())
    );
    assert_eq!(
        claude::compact_model("groq/llama", "manual", "summarize"),
        None
    );
}
