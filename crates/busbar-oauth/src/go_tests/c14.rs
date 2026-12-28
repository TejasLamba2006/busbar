//! Go `workbuddy_test.go`. (`standard_test.go` is ported beside the standard refresher in
//! `busbar-executor`, `singleflight_test.go` beside the refresh lock in `busbar-chat`.)

use super::*;
use busbar_auth::token_refresh::TokenRefresher;
use busbar_core::Error;
use serde_json::json;

const WORKBUDDY: &str = "https://www.workbuddy.ai/v2/plugin/auth/token/refresh";

// The refresh token rides the X-Refresh-Token header and the envelope is the gateway's own
// {code,data} shape.
// go: internal/proxy/oauth/workbuddy_test.go::TestRefreshWorkBuddyToken
#[tokio::test]
async fn workbuddy_refresh_uses_the_header_contract_and_gateway_envelope() {
    let upstream = mock(|_, _| {
        Reply::new(200, r#"{"code":0,"data":{"accessToken":"at-2","expiresIn":7200}}"#)
            .header("content-type", "application/json")
    })
    .await;
    let conn = connection(json!({"refreshToken": "workbuddy-token-rt-1"}));
    let result = mapped(vec![upstream.at(WORKBUDDY, "")], refresher().refresh("workbuddy", &conn))
        .await
        .unwrap();
    assert_eq!(result.access_token, "at-2");
    assert_lifetime(result.expires_at, 7200);
    // The gateway may omit the rotated refresh token; the stored one stays.
    assert_eq!(result.refresh_token.as_deref(), Some("workbuddy-token-rt-1"));
    let seen = &upstream.requests()[0];
    assert_eq!(seen.header("x-refresh-token"), "workbuddy-token-rt-1");
    assert_eq!(seen.header("content-type"), "application/json");
    assert_eq!(seen.header("x-ide-type"), "WorkBuddy");
}

// A non-zero code or a missing token is a hard failure the tick reads as a status, not a silent
// no-op.
// go: internal/proxy/oauth/workbuddy_test.go::TestRefreshWorkBuddyToken_failures
#[tokio::test]
async fn workbuddy_refresh_failures_are_refresh_errors() {
    for (name, body) in [
        ("non-zero code", r#"{"code":11217,"msg":"pending"}"#),
        ("no token", r#"{"code":0,"data":{}}"#),
    ] {
        let upstream = fixed(200, body).await;
        let conn = connection(json!({"refreshToken": format!("workbuddy-failure-{name}")}));
        let error = mapped(vec![upstream.at(WORKBUDDY, "")], refresher().refresh("workbuddy", &conn))
            .await
            .expect_err(&format!("{name}: expected a failure"));
        assert!(matches!(error, Error::Upstream { .. }), "{name}: want a refresh error, got {error}");
    }
}
