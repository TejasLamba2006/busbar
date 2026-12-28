use busbar_chat::lanes::claude;
use serde_json::json;

// go: internal/handlers/chat/claude_fingerprint_test.go::TestSelectClaudeBeta
#[test]
fn claude_beta_profiles_preserve_client_and_conditional_flags() {
    let heavy = json!({"model":"claude-opus-5-5","messages":[{"role":"user","content":"hi"}]});
    let selected = claude::select_betas(
        "claude-opus-5-5",
        &heavy,
        claude::BetaOptions {
            oauth: true,
            first_party: true,
            client_beta: None,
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
    ] {
        assert!(
            selected.split(',').any(|item| item == flag),
            "{flag}: {selected}"
        );
    }
    assert!(!selected.contains("fast-mode-2026-02-01"));
    let first_party = claude::select_betas(
        "claude-sonnet-4-5",
        &json!({"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}),
        claude::BetaOptions {
            oauth: true,
            first_party: true,
            client_beta: None,
            client: None,
        },
    );
    assert!(first_party.starts_with("claude-code-20250219,oauth-2025-04-20,"));
    let mid_system = json!({"model":"claude-sonnet-4-5","system":"brief","messages":[{"role":"user","content":"hi"},{"role":"system","content":"reminder"}]});
    assert!(
        claude::select_betas(
            "claude-sonnet-4-5",
            &mid_system,
            claude::BetaOptions::default()
        )
        .contains("mid-conversation-system-2026-04-07")
    );
    assert!(
        claude::select_betas(
            "claude-sonnet-4-5[1m]",
            &heavy,
            claude::BetaOptions::default()
        )
        .contains("context-1m-2025-08-07")
    );
    let client =
        "claude-code-20250219,oauth-2025-04-20,redact-thinking-2026-02-12,some-future-beta";
    let native = claude::select_betas(
        "claude-sonnet-4-5",
        &heavy,
        claude::BetaOptions {
            oauth: true,
            first_party: true,
            client_beta: Some(client),
            client: None,
        },
    );
    assert!(native.contains("some-future-beta"));
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestComputeClaudeCCH
#[test]
fn claude_cch_is_invariant_to_model_and_max_tokens() {
    let request = json!({"max_tokens":4096,"messages":[{"content":"hello","role":"user"}],"model":"claude-opus-5-5","system":[{"text":"x-anthropic-billing-header: cc_version=2.1.337.576; cc_entrypoint=cli; cch=00000;","type":"text"}]});
    let signature = claude::content_hash(&request);
    assert_eq!(signature, "2b920");
    let mut changed = request.clone();
    changed["model"] = json!("claude-sonnet-4-5");
    changed.as_object_mut().unwrap().remove("max_tokens");
    assert_eq!(claude::content_hash(&changed), signature);
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestSignClaudeBillingReplacesPlaceholder
#[test]
fn claude_sign_billing_changes_only_placeholder() {
    let mut request = json!({"model":"claude-opus-5-5","max_tokens":1024,"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.337.576; cc_entrypoint=cli; cch=00000;"}],"messages":[{"role":"user","content":"hi"}]});
    assert!(claude::sign_billing(&mut request));
    let text = request["system"][0]["text"].as_str().unwrap();
    assert!(text.contains("cch=45d07;"));
    assert!(
        text.starts_with("x-anthropic-billing-header: cc_version=2.1.337.576; cc_entrypoint=cli; ")
    );
    let mut empty = json!({"system":[]});
    assert!(!claude::sign_billing(&mut empty));
    assert!(empty["system"].as_array().unwrap().is_empty());
}

// go: internal/handlers/chat/claude_session_test.go::TestExtractClaudeSessionIdFromUserId
#[test]
fn claude_session_uuid_accepts_uuid_and_strips_prefix() {
    let uuid = "11111111-2222-3333-4444-555555555555";
    assert_eq!(claude::session_uuid(uuid), uuid);
    assert_eq!(claude::session_uuid(&format!("claude:{uuid}")), uuid);
    let prefixed = claude::session_uuid("claude:session-abc");
    assert_eq!(prefixed, claude::session_uuid("session-abc"));
    assert_eq!(prefixed.len(), 36);
}

// go: internal/handlers/chat/claude_compact_test.go::TestClaudeCompactModel_OnlyMarkedTriggersOverride
#[test]
fn claude_compact_model_refuses_invalid_inputs() {
    for invalid in ["", "groq,other", "\n", "[1m]", &"m".repeat(513)] {
        assert!(!claude::valid_compact_model(invalid), "{invalid:?}");
    }
    assert!(claude::valid_compact_model("groq/model[1m]"));
    assert_eq!(
        claude::compact_model(" groq/model ", "REACTIVE", ""),
        Some("groq/model".into())
    );
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestComputeClaudeBuildHash
#[test]
fn claude_build_hash_positions_follow_utf8_bytes() {
    assert_eq!(claude::build_hash("hello world", "2.1.337"), "576");
    assert_eq!(claude::build_hash("", "2.1.337"), "089");
    assert_eq!(claude::build_hash("hi", "2.1.337"), "089");
    // Go indexes bytes: a two-byte character shifts the sampled positions.
    assert_ne!(
        claude::build_hash("ééééé hello world again", "2.1.337"),
        claude::build_hash("eeeee hello world again", "2.1.337")
    );
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestExtractFirstUserMessageText
#[test]
fn claude_first_message_fallbacks_match_cli() {
    let body = json!({"messages":[{"role":"user","content":[{"type":"text","text":"<system-reminder>reminder</system-reminder>"},{"type":"text","text":"first"},{"type":"text","text":"second"}]}]});
    assert_eq!(claude::first_user_message_text(&body), "first");
    let reminder_only = json!({"messages":[{"role":"user","content":[{"type":"text","text":"<system-reminder>only"}]}]});
    assert_eq!(
        claude::first_user_message_text(&reminder_only),
        "<system-reminder>only"
    );
    let no_text = json!({"messages":[{"role":"user","content":[{"type":"image","source":{}}]}]});
    assert_eq!(claude::first_user_message_text(&no_text), "");
}

#[test]
fn claude_compact_model_request_is_available_for_marked_turns() {
    let marked = claude::compact_model("groq/llama-3.3-70b", "manual", "compaction");
    assert_eq!(marked.as_deref(), Some("groq/llama-3.3-70b"));
}
