use super::*;
use crate::usage::live::testutil::{Reply, client, serve};

// go: internal/handlers/dashboard/usage_freebuff_test.go::TestFetchFreebuffUsage_MapsFreebucksAndActiveSession
#[tokio::test]
async fn maps_freebucks_and_active_session() {
    let mock = serve(|seen| {
        if seen.path != "/api/v1/freebuff/session" {
            Reply::status(404)
        } else if seen.header("authorization") != "Bearer fb-secret-token" {
            Reply::with_body(401, "unauthorized")
        } else {
            Reply::json(
                r#"{"status":"active","currentModel":"deepseek/deepseek-v4-flash","expiresAt":"2026-11-14T05:00:00Z","tier":"free",
                    "freebucks":{"daily":{"limit":100,"spent":25,"remaining":75,"resetAt":"2026-11-14T12:00:00Z"},"wallet":{"balance":50}}}"#,
            )
        }
    })
    .await;
    let res = fetch_freebuff_usage(&client(), "fb-secret-token", &mock.url).await;
    assert_eq!(res.message, "");
    assert_eq!(res.plan, "free");
    let daily = &res.quotas["daily"];
    assert_eq!(
        (
            daily["used"].as_f64(),
            daily["total"].as_f64(),
            daily["remaining"].as_f64()
        ),
        (Some(25.0), Some(100.0), Some(75.0))
    );
    assert_eq!(daily["currency"], "Freebucks");
    let wallet = &res.quotas["wallet"];
    assert_eq!(wallet["remaining"].as_f64(), Some(50.0));
    assert_eq!(wallet["isCreditBalance"], true);
    let session = &res.quotas["active_session"];
    assert_eq!(
        (session["used"].as_i64(), session["total"].as_i64()),
        (Some(1), Some(1))
    );
}

// go: internal/handlers/dashboard/usage_freebuff_test.go::TestFetchFreebuffUsage_Unauthorized
#[tokio::test]
async fn unauthorized() {
    let mock = serve(|_| Reply::status(401)).await;
    let res = fetch_freebuff_usage(&client(), "bad-token", &mock.url).await;
    assert!(res.message.contains("sign in again"), "{}", res.message);
}

// go: internal/handlers/dashboard/usage_freebuff_test.go::TestFetchFreebuffUsage_EmptyCredential
#[tokio::test]
async fn empty_credential() {
    let res = fetch_freebuff_usage(&client(), "", "https://www.codebuff.com").await;
    assert!(res.message.contains("no credential"), "{}", res.message);
}

#[test]
fn session_url_strips_chat_suffixes() {
    assert_eq!(
        session_status_url(""),
        "https://www.codebuff.com/api/v1/freebuff/session"
    );
    assert_eq!(
        session_status_url("https://x.test/v1/"),
        "https://x.test/api/v1/freebuff/session"
    );
    assert_eq!(
        session_status_url("https://x.test/chat/completions"),
        "https://x.test/api/v1/freebuff/session"
    );
    assert_eq!(
        session_status_url("https://x.test"),
        "https://x.test/api/v1/freebuff/session"
    );
}
