//! The real account uuid comes from the OAuth profile, is cached per connection, and a miss keeps
//! the derived one. Own test binary: the profile URL and cache are process-wide.

mod common;

use common::{Reply, spawn_mock};
use busbar_chat::lanes::{claude, claude_account};
use serde_json::{Value, json};

const REAL: &str = "11111111-2222-4333-8444-555555555555";

fn user_id(body: &Value) -> String {
    body.pointer("/metadata/user_id").and_then(Value::as_str).unwrap_or_default().to_owned()
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestApplyClaudeCloaking_AccountUUIDFromProfile
#[tokio::test]
async fn account_uuid_comes_from_the_profile_and_is_cached() {
    let profile = spawn_mock(|_, _| Reply::json(200, &json!({"account": {"uuid": REAL}}).to_string())).await;
    claude_account::set_profile_url(&profile.url);

    let uuid = claude_account::account_uuid("conn-profile", "sk-ant-oat-test", None, "2.1.337").await;
    assert_eq!(uuid.as_deref(), Some(REAL));
    let headers = profile.headers.lock().last().cloned().expect("profile request");
    assert_eq!(headers.get("anthropic-beta").map(String::as_str), Some("oauth-2025-04-20"));
    assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer sk-ant-oat-test"));
    assert_eq!(headers.get("user-agent").map(String::as_str), Some("claude-cli/2.1.337 (external, cli)"));

    let mut real = json!({"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]});
    claude::cloak_request(&mut real, "sk-ant-oat-test", "sess-1", "conn-profile", "2.1.337", uuid.as_deref());
    assert!(user_id(&real).contains(REAL), "{}", user_id(&real));

    // No connection id, or a key that is not a subscription token, never reaches the profile.
    assert_eq!(claude_account::account_uuid("", "sk-ant-oat-test", None, "2.1.337").await, None);
    assert_eq!(claude_account::account_uuid("conn-key", "sk-ant-api03-x", None, "2.1.337").await, None);
    let mut derived = json!({"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]});
    claude::cloak_request(&mut derived, "sk-ant-oat-test", "sess-1", "", "2.1.337", None);
    assert!(!user_id(&derived).contains(REAL));
    assert_ne!(user_id(&derived), user_id(&real));

    // The second look is the cache's.
    let again = claude_account::account_uuid("conn-profile", "sk-ant-oat-test", None, "2.1.337").await;
    assert_eq!(again.as_deref(), Some(REAL));
    assert_eq!(profile.hits(), 1, "one profile request per connection per TTL");

    // A failed lookup keeps the derived uuid and is not retried at once.
    let profile = spawn_mock(|_, _| Reply::json(401, r#"{"error":"nope"}"#)).await;
    claude_account::set_profile_url(&profile.url);
    assert_eq!(claude_account::account_uuid("conn-miss", "sk-ant-oat-test", None, "2.1.337").await, None);
    assert_eq!(claude_account::account_uuid("conn-miss", "sk-ant-oat-test", None, "2.1.337").await, None);
    assert_eq!(profile.hits(), 1, "a miss pauses the lookup for minutes");
}
