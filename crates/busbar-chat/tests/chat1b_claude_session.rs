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

// go: internal/handlers/chat/claude_session_test.go::TestClaudeSessionIDFromBody
#[test]
fn claude_session_id_from_body_prefers_explicit_metadata_session() {
    fn from_body(raw: &str) -> String {
        let Ok(body) = serde_json::from_str::<serde_json::Value>(raw) else {
            return String::new();
        };
        let Some(metadata) = body.get("metadata") else {
            return String::new();
        };
        if let Some(session) = metadata
            .get("session_id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
        {
            return session.to_owned();
        }
        metadata
            .get("user_id")
            .and_then(serde_json::Value::as_str)
            .map_or_else(String::new, claude::extract_session_id_from_user_id)
    }
    assert_eq!(
        from_body(r#"{"metadata":{"session_id":"sess-3","user_id":"sess-2"}}"#),
        "sess-3"
    );
    assert_eq!(from_body(r#"{"metadata":{"user_id":"sess-2"}}"#), "sess-2");
    assert_eq!(from_body(r#"{"model":"claude"}"#), "");
    assert_eq!(from_body(r#"{"metadata":{}}"#), "");
}
