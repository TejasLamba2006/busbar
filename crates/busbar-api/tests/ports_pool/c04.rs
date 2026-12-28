//! Go dashboard settings tests for the session timeout (login, TOTP and connection-model ports live
//! beside the code they check: `busbar-server/tests/ports_pool_c04_auth.rs`, `providers/ports_pool_c04.rs`).

use std::time::SystemTime;

use axum::http::{HeaderValue, StatusCode, header};
use busbar_auth::TOKEN_TTL;

use crate::support::*;

// go: internal/handlers/dashboard/auth_test.go::TestHandleUpdateSettings_ReissuesCookieOnSessionTimeoutChange
#[tokio::test]
async fn update_settings_reissues_cookie_on_session_timeout_change() {
    let (_file, state) = state();
    store_password(&state, "s3cret-pass").await;
    let settings = settings_raw(&state);
    let hash = settings["password"].as_str().unwrap();
    let token = busbar_auth::sign_session(&state.auth.jwt_secret, SystemTime::now(), TOKEN_TTL, 0, hash).unwrap();

    let mut req = request("PUT", "/api/settings", Some(r#"{"sessionTimeout":"never"}"#));
    req.headers_mut().insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("auth_token={token}")).unwrap(),
    );
    let res = send(&state, Group::Dashboard, req).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.text());

    let reissued = res.session_cookie();
    assert!(!reissued.is_empty(), "changing sessionTimeout must re-issue the caller's session cookie");
    let cookie = res
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("auth_token="))
        .unwrap();
    let want = format!("Max-Age={}", 400 * 24 * 60 * 60);
    assert!(cookie.contains(&want), "re-issued cookie must carry {want}: {cookie}");
    let claims = busbar_auth::verify_session(&reissued, &state.auth.jwt_secret, SystemTime::now())
        .expect("re-issued session cookie must decode");
    assert_eq!(claims.exp, 0, "re-issued never token has no expiry");
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleUpdateSettings_RejectsUnknownSessionTimeout
#[tokio::test]
async fn update_settings_rejects_unknown_session_timeout() {
    let (_file, state) = state();
    let res = call(&state, "PUT", "/api/settings", Some(r#"{"sessionTimeout":"30m"}"#)).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST, "{}", res.text());
    assert!(res.text().contains("sessionTimeout"), "error must name sessionTimeout: {}", res.text());
}
