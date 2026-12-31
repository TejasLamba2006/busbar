use busbar_chat::lanes::claude;

// go: internal/handlers/chat/claude_session_test.go::TestExtractClaudeSessionIdFromUserId
#[test]
fn claude_session_id_parser_matches_bare_and_user_id_shapes() {
    for (input, expected) in [
        (
            r#"{"device_id":"d","account_uuid":"a","session_id":"11111111-2222-3333-4444-555555555555"}"#,
            "11111111-2222-3333-4444-555555555555",
        ),
        ("abcdef-123456", "abcdef-123456"),
        ("claude:abcdef-123456", "abcdef-123456"),
        ("CLAUDE:abcdef-123456", "abcdef-123456"),
        ("  Claude:  abcdef-123456 ", "Claude:  abcdef-123456"),
        (r#"{"session_id":"#, ""),
        ("", ""),
        ("claude:   ", ""),
    ] {
        assert_eq!(
            claude::extract_session_id_from_user_id(input),
            expected,
            "{input:?}"
        );
    }
}
