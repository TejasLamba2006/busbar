mod common;

use common::{Reply, json_reply, serve};
use busbar_providers::oauth::{
    OAuthClientConfig, OAuthConnectionData, OAuthRefreshError, RefreshError,
    is_refresh_unauthorized, refresh_token, refresh_token_with_client,
};
use std::time::Duration;

fn config(token_url: String) -> OAuthClientConfig {
    OAuthClientConfig {
        client_id: "cid".into(),
        client_secret: "cs".into(),
        token_url,
    }
}

fn rejected(status: u16) -> RefreshError {
    RefreshError::Rejected(OAuthRefreshError {
        status,
        body: "invalid_grant".into(),
    })
}

// go: internal/providers/oauth_status_test.go::TestIsRefreshUnauthorized
#[test]
fn is_refresh_unauthorized_cases() {
    let transport = RefreshError::Transport("dial tcp: i/o timeout".into());
    let untyped_401 = RefreshError::Parse("token refresh rejected with status 401".into());
    let cases = [
        ("rejected grant", rejected(401), true),
        ("invalid request", rejected(400), false),
        ("forbidden", rejected(403), false),
        ("token endpoint down", rejected(500), false),
        ("transport failure", transport, false),
        // The status is read off the error, not out of its text.
        ("untyped message naming 401", untyped_401, false),
    ];
    for (name, error, want) in cases {
        assert_eq!(is_refresh_unauthorized(&error), want, "{name}");
    }
}

// go: internal/providers/oauth_status_test.go::TestRefreshToken_SurfacesRejectionStatus
#[tokio::test]
async fn refresh_token_surfaces_rejection_status() {
    for (name, status, want) in [
        ("revoked grant", 401, true),
        ("invalid request", 400, false),
        ("token endpoint down", 500, false),
    ] {
        let server = serve(move |_, _| json_reply(status, r#"{"error":"invalid_grant"}"#)).await;
        let error = refresh_token(&config(server.url("/")), "rt")
            .await
            .expect_err(name);
        assert_eq!(is_refresh_unauthorized(&error), want, "{name}: {error}");
        let RefreshError::Rejected(rejected) = error else {
            panic!("{name}: not an OAuthRefreshError")
        };
        assert_eq!(rejected.status, status, "{name}");
    }
}

// go: internal/providers/oauth_status_test.go::TestRefreshErrorTruncatesEchoedGrant
#[tokio::test]
async fn refresh_error_truncates_echoed_grant() {
    let echoed = "a".repeat(512);
    let server = serve(move |_, _| json_reply(401, &echoed)).await;
    let error = refresh_token(&config(server.url("/")), "rt")
        .await
        .expect_err("rejection");
    let RefreshError::Rejected(rejected) = error else {
        panic!("not an OAuthRefreshError")
    };
    assert!(
        rejected.body.len() <= 200,
        "body length = {}",
        rejected.body.len()
    );
}

// go: internal/providers/oauth_status_test.go::TestOAuthConnectionData_IsExpired
#[test]
fn oauth_connection_data_is_expired() {
    let now = chrono::Utc::now();
    let rfc3339 =
        |delta: chrono::Duration| (now + delta).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let cases = [
        (
            "empty expiresAt is not expired (unknown/non-expiring)",
            String::new(),
            false,
        ),
        (
            "far future expiresAt is not expired",
            rfc3339(chrono::Duration::hours(24)),
            false,
        ),
        (
            "past expiresAt is expired",
            rfc3339(chrono::Duration::minutes(-5)),
            true,
        ),
        (
            "expires within buffer (30s from now) is expired",
            rfc3339(chrono::Duration::seconds(30)),
            true,
        ),
        (
            "invalid format is considered expired",
            "not-a-timestamp".into(),
            true,
        ),
    ];
    for (name, expires_at, want) in cases {
        let data = OAuthConnectionData {
            expires_at,
            ..OAuthConnectionData::default()
        };
        assert_eq!(data.is_expired(), want, "{name}");
    }
}

// go: internal/providers/oauth_status_test.go::TestRefreshToken_EnforcesClientTimeout
#[tokio::test]
async fn refresh_token_enforces_client_timeout() {
    let server = serve(|_, _| Reply::Hang).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(50))
        .build()
        .unwrap();
    let error = refresh_token_with_client(&client, &config(server.url("/")), "rt")
        .await
        .expect_err("expected timeout error from refresh_token");
    assert!(
        matches!(error, RefreshError::Transport(_)),
        "expected transport timeout error, got {error:?}"
    );
}

// go: internal/providers/oauth_status_test.go::TestRefreshTokenWithContext_HonorsCancel
#[tokio::test]
async fn refresh_token_with_context_honors_cancel() {
    // Cancelling a Rust future is dropping it: the in-flight request must abort,
    // which the origin observes as the client disconnecting.
    let server = serve(|_, _| Reply::Hang).await;
    let cfg = config(server.url("/"));
    let outcome = tokio::time::timeout(Duration::from_millis(40), refresh_token(&cfg, "rt")).await;
    assert!(
        outcome.is_err(),
        "the refresh must still be pending at the deadline"
    );
    tokio::time::timeout(Duration::from_secs(5), server.client_gone.notified())
        .await
        .expect("dropping the refresh future must close the connection");
}

// go: internal/providers/oauth_status_test.go::TestRefreshToken_LimitsResponseBody
#[tokio::test]
async fn refresh_token_limits_response_body() {
    let payload = "x".repeat(2 << 20);
    let server = serve(move |_, _| json_reply(500, &payload)).await;
    let error = refresh_token(&config(server.url("/")), "rt")
        .await
        .expect_err("rejection");
    let RefreshError::Rejected(rejected) = error else {
        panic!("expected OAuthRefreshError, got {error:?}")
    };
    assert_eq!(rejected.status, 500);
    assert_eq!(rejected.body.len(), 200);
}
