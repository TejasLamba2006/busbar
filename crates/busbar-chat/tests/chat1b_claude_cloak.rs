use busbar_chat::lanes::claude;
use serde_json::{Value, json};

fn identity(request: &Value) -> Value {
    let raw = request
        .pointer("/metadata/user_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    serde_json::from_str(raw).unwrap_or(Value::Null)
}

// go: internal/handlers/chat/claude_cloaking_fingerprint_test.go::TestApplyClaudeCloakingBillingShape
#[test]
fn claude_oauth_cloak_billing_shape_matches_cli() {
    let mut body =
        json!({"model":"claude-opus-5-5","messages":[{"role":"user","content":"hello world"}]});
    claude::cloak_request(
        &mut body,
        "sk-ant-oat-token",
        "session-1",
        "conn-1",
        "2.1.337",
        None,
    );
    assert_eq!(
        body.pointer("/system/0/text").and_then(Value::as_str),
        Some("x-anthropic-billing-header: cc_version=2.1.337.576; cc_entrypoint=cli; cch=00000;")
    );
}

// go: internal/handlers/chat/claude_cloaking_fingerprint_test.go::TestApplyClaudeCloakingInjectsIdentityLine
#[test]
fn claude_oauth_cloak_injects_identity_and_keeps_client_system() {
    let mut body = json!({"model":"claude-opus-5-5","system":"be brief","messages":[{"role":"user","content":"hi"}]});
    claude::cloak_request(
        &mut body,
        "sk-ant-oat-token",
        "session-1",
        "conn-1",
        "2.1.337",
        None,
    );
    let system = body["system"].as_array().unwrap();
    assert_eq!(system.len(), 3);
    assert!(
        system[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("x-anthropic-billing-header:")
    );
    assert!(
        system[1]["text"]
            .as_str()
            .unwrap()
            .contains("You are Claude Code")
    );
    assert_eq!(system[2]["text"], "be brief");
}

// go: internal/handlers/chat/claude_cloaking_fingerprint_test.go::TestApplyClaudeCloakingKeepsClientIdentityLine
#[test]
fn claude_oauth_cloak_keeps_existing_identity_line_once() {
    let mut body = json!({"model":"claude-opus-5-5","system":"You are Claude Code, Anthropic's official CLI for Claude.","messages":[{"role":"user","content":"hi"}]});
    claude::cloak_request(&mut body, "token", "session-1", "conn-1", "2.1.337", None);
    let system = body["system"].as_array().unwrap();
    assert_eq!(
        system
            .iter()
            .filter(|item| item["text"]
                .as_str()
                .unwrap_or_default()
                .contains("You are Claude Code"))
            .count(),
        1
    );
}

// go: internal/handlers/chat/claude_cloaking_fingerprint_test.go::TestApplyClaudeCloakingRebuildsIdentity
#[test]
fn claude_oauth_cloak_rebuilds_identity_from_connection() {
    let mut body = json!({"model":"claude-opus-5-5","metadata":{"user_id":"claude:old-session"},"messages":[{"role":"user","content":"hi"}]});
    claude::cloak_request(&mut body, "token", "session-1", "conn-1", "2.1.337", None);
    let user = identity(&body);
    assert!(
        user["device_id"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(
        user["account_uuid"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert_eq!(
        user["session_id"],
        claude::session_uuid("session-1")
    );
}

// go: internal/handlers/chat/claude_cloaking_fingerprint_test.go::TestApplyClaudeCloakingStablePerConnection
#[test]
fn claude_oauth_identity_is_stable_per_connection() {
    let first = claude::connection_identity("old-token", "conn-1");
    let refreshed = claude::connection_identity("new-token", "conn-1");
    let other = claude::connection_identity("new-token", "conn-2");
    assert_eq!(first, refreshed);
    assert_ne!(first, other);
}

// go: internal/handlers/chat/claude_cloaking_fingerprint_test.go::TestApplyClaudeCloakingSignsFinalBody
#[test]
fn claude_oauth_cloak_signs_final_body_once() {
    let mut body =
        json!({"model":"claude-opus-5-5","messages":[{"role":"user","content":"hello"}]});
    claude::cloak_request(&mut body, "token", "session-1", "conn-1", "2.1.337", None);
    assert!(claude::sign_billing(&mut body));
    let signed = body["system"][0]["text"].as_str().unwrap().to_owned();
    assert!(signed.contains("cch=") && !signed.contains("cch=00000;"));
    assert!(claude::sign_billing(&mut body));
    assert_eq!(
        body["system"][0]["text"], signed,
        "signing should be idempotent"
    );
}
