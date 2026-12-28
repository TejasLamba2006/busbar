//! Batch of ported Go tests: `internal/proxy/oauth/standard_test.go` (the standard OAuth2 refresh
//! grant, `busbar_providers::oauth`). The rest of the Go package's tests live in `busbar-oauth`
//! (`go_tests`) and `busbar-chat` (`service_oauth_go_tests.rs`), which own the code they check.

use super::super::support::{Reply, mock};
use axum::body::Body;
use bytes::Bytes;
use busbar_providers::oauth::{
    OAuthClientConfig, RefreshError, is_refresh_unauthorized, refresh_token, refresh_token_with_client,
};
use std::time::Duration;

fn config(token_url: &str) -> OAuthClientConfig {
    OAuthClientConfig {
        client_id: "cid".into(),
        client_secret: "cs".into(),
        token_url: token_url.to_owned(),
    }
}

// Antigravity and every other provider on a plain OAuth2 grant refresh through this refresher, so
// a revoked grant has to arrive at the router as a status it can read, not as a sentence.
// go: internal/proxy/oauth/standard_test.go::TestStandardRefresher_SurfacesRejectionStatus
#[tokio::test]
async fn standard_refresher_surfaces_the_rejection_status() {
    for (name, status, want) in [
        ("revoked grant", 401, true),
        ("invalid request", 400, false),
        ("token endpoint down", 500, false),
    ] {
        let upstream = mock(move |_, _| Reply::new(status, r#"{"error":"invalid_grant"}"#)).await;
        let error = refresh_token_with_client(&reqwest::Client::new(), &config(&upstream.url), "rt")
            .await
            .expect_err(&format!("{name}: refresh against a {status} endpoint returned no error"));
        assert_eq!(is_refresh_unauthorized(&error), want, "{name}: {error}");
        let RefreshError::Rejected(rejected) = &error else {
            panic!("{name}: error is not an OAuthRefreshError: {error}");
        };
        assert_eq!(rejected.status, status, "{name}");
    }
}

// The grant is in the body the token endpoint gets; an error that echoes it would write a live
// credential into the logs.
// go: internal/proxy/oauth/standard_test.go::TestStandardRefresher_TruncatesEchoedGrant
#[tokio::test]
async fn standard_refresher_truncates_an_echoed_grant() {
    let upstream = mock(|_, _| Reply::new(401, vec![0u8; 4096])).await;
    let error = refresh_token_with_client(&reqwest::Client::new(), &config(&upstream.url), "rt")
        .await
        .unwrap_err();
    let RefreshError::Rejected(rejected) = &error else {
        panic!("error is not an OAuthRefreshError: {error}");
    };
    assert!(rejected.body.len() <= 200, "body length = {}, want it truncated to 200", rejected.body.len());
}

// go: internal/proxy/oauth/standard_test.go::TestStandardRefresher_NilClientFallsBackToBoundedDefault
#[tokio::test]
async fn standard_refresher_without_a_client_uses_the_bounded_default() {
    let upstream = mock(|_, _| {
        Reply::new(200, r#"{"access_token":"tok-1","expires_in":3600}"#)
            .header("content-type", "application/json")
    })
    .await;
    let got = refresh_token(&config(&upstream.url), "rt").await.expect("a client-less refresh succeeds");
    assert_eq!(got.access_token, "tok-1");
}

// An oversized error body is read only up to the cap. The upstream never stops sending: an
// uncapped read would hang until the client timeout instead of failing with the first 200 bytes.
// go: internal/proxy/oauth/standard_test.go::TestStandardRefresher_CapsOversizedErrorBody
#[tokio::test]
async fn standard_refresher_caps_an_oversized_error_body() {
    let upstream = mock(|_, _| {
        let endless = futures::stream::repeat_with(|| Ok::<_, std::convert::Infallible>(Bytes::from(vec![b'a'; 64 * 1024])));
        Reply {
            body: Body::from_stream(endless),
            ..Reply::new(500, "")
        }
    })
    .await;
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        refresh_token_with_client(&reqwest::Client::new(), &config(&upstream.url), "rt"),
    )
    .await
    .expect("the read is capped, so the refresh ends without waiting for the upstream")
    .unwrap_err();
    let RefreshError::Rejected(rejected) = &error else {
        panic!("expected an OAuthRefreshError, got {error}");
    };
    assert_eq!(rejected.body.len(), 200);
}
