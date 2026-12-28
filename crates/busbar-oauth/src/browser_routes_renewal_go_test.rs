//! Ports of `internal/proxy/executor/deepseek_web_renewal_test.go`: the renewal route against a
//! real repository over a temporary database; only the browser is stood in for.

use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::browser::deepseek::DeepSeekResult;

fn seed(state: &ApiState, provider: &str, data: &str) {
    let payload: Value = serde_json::from_str(data).expect("seed payload");
    state
        .repo
        .create_provider_connection(
            "conn",
            provider,
            "apikey",
            "renewal",
            Some(3),
            payload.as_object().expect("object payload"),
        )
        .expect("seed connection");
}

/// What the stand-in browser produces: `(userToken, cookie)`.
fn result(token: &str, cookie: &str) -> (String, String) {
    (token.into(), cookie.into())
}

/// Posts the renewal with `browser` standing in for the sign-in.
async fn renew(state: &ApiState, browser: Result<(String, String), String>) -> (StatusCode, Value) {
    let response = routes_with(move || {
        let browser = browser.clone().map(|(user_token, cookie_header)| DeepSeekResult {
            user_token,
            cookie_header,
            user_agent: "test-agent".into(),
        });
        async move { browser }
    })
    .with_state(state.clone())
    .oneshot(
        Request::post("/api/connections/conn/renew-deepseek")
            .body(Body::empty())
            .expect("request"),
    )
    .await
    .expect("response");
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.expect("body");
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn stored(state: &ApiState) -> String {
    state
        .repo
        .get_provider_connection_by_id("conn")
        .expect("read the connection back")
        .expect("the connection is gone")
        .data
}

// go: internal/proxy/executor/deepseek_web_renewal_test.go::TestDeepSeekRenewalStoresTheNewCredential
#[tokio::test]
async fn renewal_stores_the_new_credential() {
    let (state, _dir) = crate::test_support::test_state();
    seed(
        &state,
        "deepseek-web",
        r#"{"apiKey":"the-old-token","providerSpecificData":{"deepSeekCookie":"ds_session_id=old"}}"#,
    );
    let (status, body) = renew(&state, Ok(result("the-new-token", "ds_session_id=new"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["renewed"], true, "the renewal reported nothing renewed");
    assert_eq!(body["userToken"], "the-new-token");

    let raw: Value = serde_json::from_str(&stored(&state)).expect("the stored payload is JSON");
    assert_eq!(raw["apiKey"], "the-new-token");
    assert_eq!(raw["providerSpecificData"]["deepSeekCookie"], "ds_session_id=new");
}

// go: internal/proxy/executor/deepseek_web_renewal_test.go::TestDeepSeekRenewalLeavesTheRestOfTheRowAlone
#[tokio::test]
async fn renewal_leaves_the_rest_of_the_row_alone() {
    let (state, _dir) = crate::test_support::test_state();
    seed(
        &state,
        "deepseek-web",
        r#"{"apiKey":"old","name":"kept","priority":7,"providerSpecificData":{"deepSeekCookie":"c","other":"kept-too"}}"#,
    );
    let (status, _) = renew(&state, Ok(result("new", "c2"))).await;
    assert_eq!(status, StatusCode::OK);

    let raw: Value = serde_json::from_str(&stored(&state)).expect("the stored payload is JSON");
    assert_eq!(raw["name"], "kept");
    assert_eq!(raw["priority"], json!(7));
    assert_eq!(raw["providerSpecificData"]["other"], "kept-too");
}

// go: internal/proxy/executor/deepseek_web_renewal_test.go::TestDeepSeekRenewalStoresNothingWithoutAToken
#[tokio::test]
async fn renewal_stores_nothing_without_a_token() {
    let (state, _dir) = crate::test_support::test_state();
    seed(&state, "deepseek-web", r#"{"apiKey":"the-old-token"}"#);
    let (status, _) = renew(&state, Ok(result("", "ds_session_id=new"))).await;
    assert_ne!(status, StatusCode::OK, "the renewal reported success with no token");
    assert_eq!(stored(&state), r#"{"apiKey":"the-old-token"}"#);
}

// go: internal/proxy/executor/deepseek_web_renewal_test.go::TestDeepSeekRenewalRefusesAnotherProvider
#[tokio::test]
async fn renewal_refuses_another_provider() {
    let (state, _dir) = crate::test_support::test_state();
    seed(&state, "gemini-web", r#"{"apiKey":"keep"}"#);
    let (status, _) = renew(&state, Ok(result("t", ""))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "the renewal accepted another provider's connection");
    assert_eq!(stored(&state), r#"{"apiKey":"keep"}"#);
}

// go: internal/proxy/executor/deepseek_web_renewal_test.go::TestDeepSeekRenewalReportsAFailedBrowser
#[tokio::test]
async fn renewal_reports_a_failed_browser() {
    let (state, _dir) = crate::test_support::test_state();
    seed(&state, "deepseek-web", r#"{"apiKey":"the-old-token"}"#);
    let (status, _) = renew(
        &state,
        Err("the browser window was closed before the sign-in completed".into()),
    )
    .await;
    assert_ne!(status, StatusCode::OK, "the renewal reported success with a failed browser");
    assert_eq!(stored(&state), r#"{"apiKey":"the-old-token"}"#);
}

// go: internal/proxy/executor/deepseek_web_renewal_test.go::TestDeepSeekRenewalClearsStaleHealth
#[tokio::test]
async fn renewal_clears_stale_health() {
    let (state, _dir) = crate::test_support::test_state();
    let future = "2099-01-01T00:00:00Z";
    seed(
        &state,
        "deepseek-web",
        &format!(
            r#"{{"apiKey":"old","rateLimitedUntil":"{future}","modelLock_deepseek-v4-flash-think":"{future}","providerSpecificData":{{"deepSeekCookie":"c","other":"kept"}}}}"#
        ),
    );
    let (status, _) = renew(&state, Ok(result("new", "c2"))).await;
    assert_eq!(status, StatusCode::OK);

    let raw: Value = serde_json::from_str(&stored(&state)).expect("the stored payload is JSON");
    assert_eq!(raw["apiKey"], "new");
    assert!(raw.get("rateLimitedUntil").is_none_or(Value::is_null), "rateLimitedUntil not cleared: {raw}");
    assert!(
        raw.get("modelLock_deepseek-v4-flash-think").is_none_or(Value::is_null),
        "model lock not cleared: {raw}"
    );
    assert_eq!(raw["providerSpecificData"]["other"], "kept");
}
