//! A combo's stored fallback override (Go `FallbackTriggerSet`) through the real route.

mod common;

use axum::http::StatusCode;
use common::{Reply, call, chat, fixture, spawn_mock};

/// The trigger list decides which failure the client sees when every member refuses: a status on the
/// list is about the account, so the last member's answer stands; any other 4xx is about the request
/// and is returned first. `[]` is what a cleared override stores and means the default list.
#[tokio::test]
async fn a_cleared_override_means_the_default_trigger_list() {
    for (stored, answer) in [(None, 500), (Some("[]"), 500), (Some("null"), 500), (Some("[429]"), 403)] {
        let refusing = spawn_mock(|_, _| Reply::json(403, r#"{"error":{"message":"not for this key"}}"#)).await;
        let broken = spawn_mock(|_, _| Reply::json(500, r#"{"error":{"message":"boom"}}"#)).await;
        let f = fixture();
        f.upstream_conn("openai", "conn-oa", 1, &refusing.url);
        f.upstream_conn("deepseek", "conn-ds", 1, &broken.url);
        f.combo("trigger-combo", &["openai/gpt-4o", "deepseek/deepseek-chat"], "fallback");
        if let Some(raw) = stored {
            f.exec(
                "UPDATE combos SET fallbackStatusCodes=?1 WHERE name='trigger-combo'",
                vec![raw.to_owned()],
            );
        }

        let (status, _, body) = call(&f.app(), "/chat/completions", &chat("trigger-combo")).await;
        assert_eq!(status, StatusCode::from_u16(answer).unwrap(), "{stored:?}: {body}");
        assert!(refusing.hits() >= 1 && broken.hits() >= 1, "every member is tried: {stored:?}");
    }
}
