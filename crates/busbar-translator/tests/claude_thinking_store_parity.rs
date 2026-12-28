use busbar_translator::claude::{
    ClaudeThinkingStore, has_claude_signature_prefix, is_valid_claude_signature,
};
use serde_json::{Value, json};

fn build_cais_signature(magic: &str, valid_inner: bool) -> String {
    let inner_magic = if valid_inner { b"CAQS" } else { b"XAQS" };
    let mut outer = vec![0x0a, magic.len() as u8];
    outer.extend_from_slice(magic.as_bytes());
    outer.extend([0x12, 6, 0x0a, 4]);
    outer.extend_from_slice(inner_magic);
    format!(
        "C{}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, outer)
    )
}

#[test]
fn test_is_valid_claude_signature_cais_caqs() {
    let valid = build_cais_signature("claude.ai 2026-01-08", true);
    assert!(is_valid_claude_signature(&valid));
    assert!(!is_valid_claude_signature(&build_cais_signature(
        "claude.ai 2026-01-08",
        false,
    )));
    assert!(!is_valid_claude_signature(&build_cais_signature(
        "evil.example 2026-01-08",
        true,
    )));
    assert!(!is_valid_claude_signature(&format!("C{}", "A".repeat(20))));
    let e_payload =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x12, 1, 2, 3]);
    let e_signature = format!("E{}", &e_payload[1..]);
    assert!(is_valid_claude_signature(&e_signature));
    assert!(has_claude_signature_prefix(&valid));
}

#[test]
fn test_claude_thinking_store_round_trip() {
    let store = ClaudeThinkingStore::new();
    let signature = build_cais_signature("claude.ai 2026-01-08", true);
    let content = vec![
        json!({"type":"thinking","thinking":"","signature":signature}),
        json!({"type":"tool_use","id":"toolu_1","name":"f","input":{}}),
    ];
    assert!(store.store(&content, "claude", "claude-sonnet-4-5", "conn1"));
    store.remember_signatures(&content, "claude", "claude-sonnet-4-5");
    assert!(store.is_known_signature(&signature, "claude", "claude-sonnet-4-5"));
    assert!(store.is_known_signature_any(&signature));
    assert!(!is_valid_claude_signature(&format!("{signature}x")));

    let segments = store
        .restore(&["toolu_1".into()], "claude", "claude-sonnet-4-5", "conn1")
        .expect("matching binding restores stored segments");
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].blocks.len(), 1);
    assert!(
        store
            .restore(&["toolu_1".into()], "claude", "claude-sonnet-4-5", "other")
            .is_none()
    );

    let body = br#"{"thinking":{"type":"enabled"},"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"f","input":{}}]}]}"#;
    let restored = store.restore_body(body, "claude", "claude-sonnet-4-5", "conn1");
    let restored_value: Value = serde_json::from_slice(&restored).unwrap();
    assert_eq!(
        restored_value["messages"][0]["content"][0]["signature"],
        signature
    );

    let recovery = store
        .thinking_recovery_body(
            r#"{"error":{"message":"invalid signature in thinking block"}}"#,
            &restored_value,
        )
        .expect("thinking signature rejection requests recovery");
    assert!(!recovery.to_string().contains("signature"));
    assert!(
        store
            .thinking_recovery_body(
                r#"{"error":{"message":"some other error"}}"#,
                &restored_value,
            )
            .is_none()
    );
}

#[test]
fn test_restore_claude_stored_thinking_body_no_thinking_object() {
    let store = ClaudeThinkingStore::new();
    assert!(store.store(
        &[
            json!({"type":"thinking","thinking":"t","signature":"sig"}),
            json!({"type":"tool_use","id":"toolu_1","name":"f","input":{}}),
        ],
        "claude",
        "claude-sonnet-4-5",
        "conn1",
    ));
    for body in [
        br#"{"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"f","input":{}}]}]}"#.as_slice(),
        br#"{"thinking":null,"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"f","input":{}}]}]}"#,
        br#"{"thinking":"enabled","messages":[]}"#,
    ] {
        let output = store.restore_body(body, "claude", "claude-sonnet-4-5", "conn1");
        assert_eq!(output.as_ref(), body);
    }
}
