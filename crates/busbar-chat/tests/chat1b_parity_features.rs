use busbar_chat::lanes::claude;
use serde_json::{Value, json};

// go: internal/handlers/chat/antigravity_project_test.go::TestExtractProjectID
#[test]
fn antigravity_project_extraction_trims_ids() {
    fn extract_project_id(value: &Value) -> String {
        value
            .as_str()
            .or_else(|| value.get("id").and_then(Value::as_str))
            .unwrap_or_default()
            .trim()
            .to_owned()
    }
    for (value, expected) in [
        (json!("proj-direct"), "proj-direct"),
        (json!({"id":" proj-object "}), "proj-object"),
        (json!({}), ""),
        (json!(123), ""),
    ] {
        assert_eq!(extract_project_id(&value), expected);
    }
}

#[test]
fn claude_beta_selection_covers_oauth_model_and_body_flags() {
    let request = json!({
        "model":"claude-opus-5-5",
        "messages":[{"role":"user","content":"hello"}],
        "speed":"fast"
    });
    let selected = claude::select_betas(
        "claude-opus-5-5",
        &request,
        claude::BetaOptions {
            oauth: true,
            first_party: true,
            client_beta: Some("some-future-beta"),
            client: None,
        },
    );
    for flag in [
        "claude-code-20250219",
        "oauth-2025-04-20",
        "interleaved-thinking-2025-05-14",
        "thinking-token-count-2026-05-13",
        "context-management-2025-06-27",
        "mid-conversation-tool-changes-2026-07-01",
        "inline-tools-2026-09-15",
        "advisor-tool-2026-03-01",
        "advanced-tool-use-2025-11-20",
        "effort-2025-11-24",
        "extended-cache-ttl-2025-04-11",
        "fast-mode-2026-02-01",
        "some-future-beta",
    ] {
        assert!(
            selected.split(',').any(|item| item == flag),
            "missing {flag}: {selected}"
        );
    }
    let basic = claude::select_betas(
        "claude-sonnet-4-5",
        &json!({"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}),
        claude::BetaOptions::default(),
    );
    assert!(!basic.contains("fast-mode-2026-02-01"));
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestBuildClaudeBillingText
#[test]
fn claude_billing_text_uses_sampled_build_hash() {
    let request =
        json!({"model":"claude-opus-5-5","messages":[{"role":"user","content":"hello world"}]});
    assert_eq!(
        claude::billing_text(&request, "2.1.337"),
        "x-anthropic-billing-header: cc_version=2.1.337.576; cc_entrypoint=cli; cch=00000;"
    );
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestClaudeEntrypointConstant
#[test]
fn claude_billing_entrypoint_is_cli() {
    let request = json!({"messages":[{"role":"user","content":"hi"}]});
    assert!(claude::billing_text(&request, "2.1.337").contains("cc_entrypoint=cli;"));
}

// go: internal/handlers/chat/claude_session_test.go::TestGenerateFakeUserID_StripsCLIPrefix
#[test]
fn claude_session_uuid_strips_cli_prefix_and_is_stable() {
    let first = claude::session_uuid("claude:session-abc");
    assert_eq!(first, claude::session_uuid("claude:session-abc"));
    assert_eq!(first, claude::session_uuid("session-abc"));
    assert_eq!(first.len(), 36);
    assert!(!first.contains("claude:"));
    // An empty key is a fresh random UUID, as in Go.
    assert_ne!(claude::session_uuid("claude:"), claude::session_uuid(""));
}

#[test]
fn claude_compact_target_requires_request_marker() {
    assert_eq!(
        claude::compact_model("groq/llama-3.3-70b", "auto", "compaction"),
        Some("groq/llama-3.3-70b".into())
    );
    for (marker, request_class) in [
        ("", "compaction"),
        ("always", "compaction"),
        ("auto", "summarize"),
    ] {
        assert_eq!(
            claude::compact_model("groq/llama-3.3-70b", marker, request_class),
            None
        );
    }
}
