//! Setup wizard, password reset, session revocation and login lockouts.

use std::time::{Duration, SystemTime};

use axum::http::{HeaderMap, HeaderValue, header};
use serde_json::{Value, json};

use crate::support::*;

const HOUR: Duration = Duration::from_secs(3600);

async fn post_setup(state: &busbar_api::ApiState, password: &str) -> Resp {
    let body = json!({"password": password}).to_string();
    public_from(
        state,
        "127.0.0.1:51000",
        request("POST", "/api/setup", Some(&body)),
    )
    .await
}

fn stored_hash(state: &busbar_api::ApiState) -> String {
    settings_raw(state)
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn cookie_headers(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("auth_token={token}")).unwrap(),
    );
    headers
}

async fn session_valid(state: &busbar_api::ApiState, token: &str) -> bool {
    busbar_auth::current_session_claims(&cookie_headers(token), &state.auth)
        .await
        .is_some()
}

/// What the login route mints: the stored epoch plus the stored hash.
fn login_token(state: &busbar_api::ApiState) -> String {
    let settings = settings_raw(state);
    let version = settings
        .get("tokenVersion")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    busbar_auth::sign_session(
        &state.auth.jwt_secret,
        SystemTime::now(),
        HOUR,
        version,
        settings
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
    .unwrap()
}

// go: internal/handlers/dashboard/setup_test.go::TestHandlePostSetup_SetsPasswordAndIssuesSession
#[tokio::test]
async fn post_setup_sets_password_and_issues_session() {
    let (_file, state) = state();
    let resp = post_setup(&state, "first-run-password").await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert!(!resp.session_cookie().is_empty(), "no session cookie");
    assert!(!stored_hash(&state).is_empty(), "no password hash stored");
    assert!(
        busbar_auth::verify_password(&state.auth, "first-run-password")
            .await
            .unwrap()
    );
    let again = post_setup(&state, "second-attempt").await;
    assert_eq!(again.status, 403);
}

// go: internal/handlers/dashboard/setup_test.go::TestHandlePostSetup_RefusesRemotePeer
#[tokio::test]
async fn post_setup_refuses_remote_peer() {
    let (_file, state) = state();
    let resp = public_from(
        &state,
        "192.0.2.10:51000",
        request("POST", "/api/setup", Some(r#"{"password":"first-run-password"}"#)),
    )
    .await;
    assert_eq!(resp.status, 403);
    assert_eq!(stored_hash(&state), "");
}

// go: internal/handlers/dashboard/setup_test.go::TestHandlePostSetup_RejectsShortPassword
#[tokio::test]
async fn post_setup_rejects_short_password() {
    let (_file, state) = state();
    assert_eq!(post_setup(&state, "short").await.status, 400);
}

// go: internal/handlers/dashboard/setup_test.go::TestHandleGetSetup_ReportsFreshAndConfigured
#[tokio::test]
async fn get_setup_reports_fresh_and_configured() {
    let (_file, state) = state();
    let get = || public_from(&state, "127.0.0.1:51000", request("GET", "/api/setup", None));
    let fresh = get().await;
    assert_eq!(fresh.status, 200);
    assert_eq!(fresh.json()["status"], true);
    assert_eq!(fresh.json()["databaseType"], "sqlite");
    store_password(&state, "configured-password").await;
    assert_eq!(get().await.json()["status"], false);
}

// go: internal/handlers/dashboard/setup_test.go::TestHandleGetSetup_ReportsFreshWhenInitialPasswordUnset
#[tokio::test]
async fn get_setup_reports_fresh_when_initial_password_unset() {
    let (_file, state) = state_with_initial(None);
    let resp = public_from(
        &state,
        "127.0.0.1:51000",
        request("GET", "/api/setup", None),
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.json()["status"], true);
}

// go: internal/handlers/dashboard/setup_test.go::TestHandlePostSetup_RefusesWhenInitialPasswordSet
#[tokio::test]
async fn post_setup_refuses_when_initial_password_set() {
    let (_file, state) = state_with_initial(Some("123456"));
    let resp = post_setup(&state, "any-password").await;
    assert_eq!(resp.status, 403);
    assert_eq!(stored_hash(&state), "");
}

// go: internal/handlers/dashboard/setup_test.go::TestHandlePostSetup_RefusesCrossSiteOrigin
#[tokio::test]
async fn post_setup_refuses_cross_site_origin() {
    let (_file, state) = state();
    let mut req = request(
        "POST",
        "/api/setup",
        Some(r#"{"password":"first-run-password"}"#),
    );
    req.headers_mut()
        .insert("origin", HeaderValue::from_static("https://evil.example"));
    req.headers_mut()
        .insert("content-type", HeaderValue::from_static("text/plain"));
    let resp = public_from(&state, "127.0.0.1:51000", req).await;
    assert_eq!(resp.status, 403);
    assert_eq!(stored_hash(&state), "");
}

// go: internal/handlers/dashboard/setup_test.go::TestHandlePostSetupSkipPassword
#[tokio::test]
async fn post_setup_skip_password() {
    let (_file, state) = state_with_initial(None);
    let skip = || {
        public_from(
            &state,
            "127.0.0.1:51000",
            request("POST", "/api/setup", Some(r#"{"skipPassword":true}"#)),
        )
    };
    let resp = skip().await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let raw = settings_raw(&state);
    assert_eq!(raw.get("requireLogin"), Some(&Value::Bool(false)));
    assert_eq!(stored_hash(&state), "");
    assert_eq!(skip().await.status, 403, "skip is not a reset");
}

// ---- reset password ----

async fn reset_from(state: &busbar_api::ApiState, peer: &str, body: &str, extra: &[(&str, &str)]) -> Resp {
    let mut req = request("POST", "/api/auth/reset-password", Some(body));
    for (name, value) in extra {
        req.headers_mut()
            .insert(axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(), HeaderValue::from_str(value).unwrap());
    }
    public_from(state, peer, req).await
}

// go: internal/handlers/dashboard/reset_password_test.go::TestHandleResetPasswordClearsTheStoredHash
#[tokio::test]
async fn reset_password_clears_the_stored_hash() {
    let (_file, state) = state();
    store_password(&state, "forgotten").await;
    assert!(!stored_hash(&state).is_empty());
    let bare = reset_from(&state, "127.10.0.1:41234", r#"{"confirm":true}"#, &[("host", "localhost:20128")]).await;
    assert_eq!(bare.status, 403, "{}", bare.text());
    assert!(!stored_hash(&state).is_empty());
    // Unlike Go, a loopback peer alone proves nothing (tunnels and proxies are loopback): CLI token.
    let resp = reset_from(&state, "127.10.0.1:41234", r#"{"confirm":true}"#, &[("host", "localhost:20128"), ("x-9r-cli-token", "cli-secret")]).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert_eq!(stored_hash(&state), "");
    assert!(busbar_auth::verify_password(&state.auth, "123456").await.unwrap());
    assert!(!busbar_auth::verify_password(&state.auth, "forgotten").await.unwrap());
}

// go: internal/handlers/dashboard/reset_password_test.go::TestHandleResetPasswordRefusesNonLocalCallers
#[tokio::test]
async fn reset_password_refuses_non_local_callers() {
    let (_file, state) = state();
    let resp = reset_from(&state, "203.0.113.7:5555", r#"{"confirm":true}"#, &[("host", "gateway.example.com")]).await;
    assert_eq!(resp.status, 403);
    assert!(resp.text().contains("localhost"), "{}", resp.text());
    let spoofed = reset_from(&state, "203.0.113.8:5555", r#"{"confirm":true}"#, &[("host", "localhost")]).await;
    assert_eq!(spoofed.status, 403, "a spoofed Host must not bypass the peer gate");
    // A valid session does not stand in for being on this machine.
    let cookie = format!("auth_token={}", login_token(&state));
    let session = reset_from(&state, "203.0.113.9:5555", r#"{"confirm":true}"#, &[("host", "localhost"), ("cookie", &cookie)]).await;
    assert_eq!(session.status, 403, "remote session");
}

// go: internal/handlers/dashboard/reset_password_test.go::TestHandleResetPasswordRefusesCrossSiteCallers
#[tokio::test]
async fn reset_password_refuses_cross_site_callers() {
    let (_file, state) = state();
    let body = r#"{"confirm":true}"#;
    // Signed in, so that only where the request comes from can refuse it (a bare peer no longer resets).
    let cookie = format!("auth_token={}", login_token(&state));
    let cookie = ("cookie", cookie.as_str());
    let cross = reset_from(&state, "127.10.0.2:41234", body, &[cookie, ("sec-fetch-site", "cross-site")]).await;
    assert_eq!(cross.status, 403, "cross-site Sec-Fetch-Site");
    let origin = reset_from(&state, "127.10.0.3:41234", body, &[cookie, ("origin", "https://evil.com")]).await;
    assert_eq!(origin.status, 403, "foreign Origin");
    let referer = reset_from(&state, "127.10.0.4:41234", body, &[cookie, ("referer", "https://evil.com/attack.html")]).await;
    assert_eq!(referer.status, 403, "foreign Referer");
    let bare = reset_from(&state, "127.10.0.7:41234", body, &[("origin", "http://localhost:20130")]).await;
    assert_eq!(bare.status, 403, "no session");
    let same = reset_from(&state, "127.10.0.5:41234", body, &[cookie, ("origin", "http://localhost:20130")]).await;
    assert_eq!(same.status, 200, "same-origin localhost Origin");
}

// go: internal/handlers/dashboard/reset_password_test.go::TestHandleResetPasswordDoesNotEchoTheDefault
#[tokio::test]
async fn reset_password_does_not_echo_the_default() {
    let (_file, state) = state();
    let resp = reset_from(&state, "127.10.0.6:41234", r#"{"confirm":true}"#, &[("host", "127.0.0.1:20128"), ("x-9r-cli-token", "cli-secret")]).await;
    // The new rule needs proof; without it this would only check a refusal.
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert!(!resp.text().contains("123456"), "{}", resp.text());
}

// go: internal/handlers/dashboard/reset_password_test.go::TestHandleResetPasswordRequiresConfirmation
#[tokio::test]
async fn reset_password_requires_confirmation() {
    let (_file, state) = state();
    store_password(&state, "forgotten").await;
    for (idx, body) in ["", "{}", r#"{"confirm":false}"#].into_iter().enumerate() {
        let peer = format!("127.10.1.{}:41234", idx + 1);
        // Proof first under the new rule, so the confirmation check is what answers.
        let resp = reset_from(&state, &peer, body, &[("x-9r-cli-token", "cli-secret")]).await;
        assert_eq!(resp.status, 400, "body {body:?}");
    }
    let bare = reset_from(&state, "127.10.1.9:41234", r#"{"confirm":true}"#, &[]).await;
    assert_eq!(bare.status, 403, "confirmation alone proves nothing");
    assert!(!stored_hash(&state).is_empty(), "a refused reset still cleared the password");
}

// go: internal/handlers/dashboard/reset_password_test.go::TestHandleResetPasswordRateLimits
#[tokio::test]
async fn reset_password_rate_limits() {
    let (_file, state) = state();
    let mut codes = Vec::new();
    // Go's bare loopback reset is refused now; the CLI token is the proof.
    let cli = [("x-9r-cli-token", "cli-secret")];
    assert_eq!(reset_from(&state, "127.10.2.3:41234", r#"{"confirm":true}"#, &[]).await.status, 403);
    for _ in 0..4 {
        let resp = reset_from(&state, "127.10.2.1:41234", r#"{"confirm":true}"#, &cli).await;
        codes.push(resp.status.as_u16());
    }
    assert_eq!(&codes[..3], &[200, 200, 200]);
    assert_eq!(codes[3], 429);
    let other = reset_from(&state, "127.10.2.2:41234", r#"{"confirm":true}"#, &cli).await;
    assert_eq!(other.status, 200, "budgets are per address");
}

// ---- session revocation ----

fn put_settings(body: &str, token: Option<&str>) -> axum::http::Request<axum::body::Body> {
    let mut req = request("PUT", "/api/settings", Some(body));
    if let Some(token) = token {
        req.headers_mut().insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("auth_token={token}")).unwrap(),
        );
    }
    req
}

fn token_version(state: &busbar_api::ApiState) -> i64 {
    settings_raw(state)
        .get("tokenVersion")
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

// go: internal/handlers/dashboard/session_revocation_test.go::TestPasswordChangeRevokesOlderSessions
#[tokio::test]
async fn password_change_revokes_older_sessions() {
    let (_file, state) = state();
    store_password(&state, "first-password").await;
    let old = login_token(&state);
    assert!(session_valid(&state, &old).await, "the login cookie must verify before the change");

    let body = r#"{"currentPassword":"first-password","newPassword":"second-password"}"#;
    let rec = send(&state, Group::Dashboard, put_settings(body, None)).await;
    assert_eq!(rec.status, 200, "{}", rec.text());
    assert_eq!(token_version(&state), 1);
    assert!(!session_valid(&state, &old).await, "a session issued before the change must stop verifying");
    let fresh = rec.session_cookie();
    assert!(!fresh.is_empty(), "the change must re-issue the caller's session cookie");
    assert!(session_valid(&state, &fresh).await, "the re-issued cookie must verify");
}

// go: internal/handlers/dashboard/session_revocation_test.go::TestPasswordChangeBumpsEpochPerChange
#[tokio::test]
async fn password_change_bumps_epoch_per_change() {
    let (_file, state) = state();
    store_password(&state, "pw-one").await;
    for (current, next) in [("pw-one", "pw-two"), ("pw-two", "pw-three")] {
        let before = token_version(&state);
        let body = json!({"currentPassword": current, "newPassword": next}).to_string();
        let rec = send(&state, Group::Dashboard, put_settings(&body, None)).await;
        assert_eq!(rec.status, 200, "{}", rec.text());
        assert_eq!(token_version(&state), before + 1);
    }
}

// go: internal/handlers/dashboard/session_revocation_test.go::TestTokenVersionIsNotWritable
#[tokio::test]
async fn token_version_is_not_writable() {
    let (_file, state) = state();
    store_password(&state, "pw-one").await;
    let change = json!({"currentPassword": "pw-one", "newPassword": "pw-two"}).to_string();
    assert_eq!(
        send(&state, Group::Dashboard, put_settings(&change, None)).await.status,
        200
    );
    for body in [
        r#"{"tokenVersion":0}"#,
        r#"{"currentPassword":"pw-two","newPassword":"pw-three","tokenVersion":0}"#,
    ] {
        let before = token_version(&state);
        let before_hash = stored_hash(&state);
        let rec = send(&state, Group::Dashboard, put_settings(body, None)).await;
        assert_eq!(rec.status, 400, "{body}: {}", rec.text());
        assert_eq!(token_version(&state), before, "tokenVersion must stay unchanged");
        assert_eq!(stored_hash(&state), before_hash, "a rejected mixed payload must not change the password");
    }
}

// go: internal/handlers/dashboard/session_revocation_test.go::TestPasswordChangeKeepsSSOClaims
#[tokio::test]
async fn password_change_keeps_sso_claims() {
    let (_file, state) = state();
    store_password(&state, "pw-one").await;
    let sso = busbar_auth::sign_sso_session(
        &state.auth.jwt_secret,
        SystemTime::now(),
        HOUR,
        0,
        "",
        true,
        "alice@example.com".into(),
        "Alice".into(),
    )
    .unwrap();
    let body = r#"{"currentPassword":"pw-one","newPassword":"pw-two"}"#;
    let rec = send(&state, Group::Dashboard, put_settings(body, Some(&sso))).await;
    assert_eq!(rec.status, 200, "{}", rec.text());
    let fresh = rec.session_cookie();
    assert!(!fresh.is_empty(), "the change must re-issue the cookie");
    let claims = busbar_auth::session_claims(&cookie_headers(&fresh), &state.auth)
        .expect("the re-issued cookie must verify");
    assert!(claims.oidc_login);
    assert_eq!(claims.email.as_deref(), Some("alice@example.com"));
    assert_eq!(claims.token_version, 1, "tv must carry the new epoch");
}

// go: internal/handlers/dashboard/session_revocation_test.go::TestPasswordResetRevokesOlderSessionsInProcess
#[tokio::test]
async fn password_reset_revokes_older_sessions_in_process() {
    let (_file, state) = state();
    store_password(&state, "before-reset").await;
    let old = login_token(&state);
    assert!(session_valid(&state, &old).await);
    let bare = reset_from(&state, "127.10.3.1:41234", r#"{"confirm":true}"#, &[("host", "localhost:20128")]).await;
    assert_eq!(bare.status, 403, "{}", bare.text());
    assert!(session_valid(&state, &old).await);
    // A bare loopback peer no longer resets; the signed-in local owner does.
    let cookie = format!("auth_token={old}");
    let rec = reset_from(&state, "127.10.3.1:41234", r#"{"confirm":true}"#, &[("host", "localhost:20128"), ("cookie", &cookie)]).await;
    assert_eq!(rec.status, 200, "{}", rec.text());
    assert!(!session_valid(&state, &old).await, "the pre-reset token still verifies after the reset");
}

// go: internal/handlers/dashboard/session_revocation_test.go::TestSetupRevokesOlderSessionsInProcess
#[tokio::test]
async fn setup_revokes_older_sessions_in_process() {
    let (_file, state) = state();
    let stale = login_token(&state);
    assert!(session_valid(&state, &stale).await, "the pre-setup token must verify before the wizard runs");
    let rec = post_setup(&state, "first-password").await;
    assert_eq!(rec.status, 200, "{}", rec.text());
    assert!(!session_valid(&state, &stale).await, "a token minted on the passwordless install still verifies after setup");
    let fresh = rec.session_cookie();
    assert!(!fresh.is_empty(), "setup must hand back a session");
    assert!(session_valid(&state, &fresh).await, "the session setup minted does not verify");
}

// ---- login lockouts ----

fn lock_ip(ip: &str) {
    for _ in 0..5 {
        busbar_auth::record_login_failure(ip, SystemTime::now());
    }
    assert!(busbar_auth::login_locked(ip, SystemTime::now()).is_some(), "ip {ip} did not lock after 5 failures");
}

static LOCKOUT_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// go: internal/handlers/dashboard/security_test.go::TestHandleLoginLockoutsListAndUnlock
#[tokio::test]
async fn login_lockouts_list_and_unlock() {
    let _guard = LOCKOUT_SERIAL.lock().await;
    for lock in busbar_auth::list_login_lockouts(SystemTime::now()) {
        busbar_auth::clear_login_lockout(&lock.ip);
    }
    let (_file, state) = state();

    let empty = call(&state, "GET", "/api/security/lockouts", None).await;
    assert_eq!(empty.status, 200);
    assert_eq!(empty.json()["lockouts"], json!([]), "empty list is an array, not null");

    lock_ip("203.0.113.10");
    tokio::time::sleep(Duration::from_millis(10)).await;
    lock_ip("203.0.113.11");

    let listed = call(&state, "GET", "/api/security/lockouts", None).await;
    let rows = listed.json()["lockouts"].as_array().cloned().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0]["ip"], "203.0.113.11", "newest lock first");
    assert_eq!(rows[1]["ip"], "203.0.113.10");
    for field in ["ip", "fails", "lockLevel", "lockUntil", "lastFailAt"] {
        assert!(rows[0].get(field).is_some(), "row missing {field}: {}", rows[0]);
    }

    let unlock = call(
        &state,
        "POST",
        "/api/security/lockouts",
        Some(r#"{"action":"unlock","ip":"203.0.113.10"}"#),
    )
    .await;
    assert_eq!(unlock.status, 200, "{}", unlock.text());
    assert!(busbar_auth::login_locked("203.0.113.10", SystemTime::now()).is_none());
    assert!(busbar_auth::login_locked("203.0.113.11", SystemTime::now()).is_some(), "unlock must not touch other IPs");

    let after = call(&state, "GET", "/api/security/lockouts", None).await;
    let rows = after.json()["lockouts"].as_array().cloned().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["ip"], "203.0.113.11");
    busbar_auth::clear_login_lockout("203.0.113.11");
}

// go: internal/handlers/dashboard/security_test.go::TestHandleUnlockLoginLockoutRejects
#[tokio::test]
async fn unlock_login_lockout_rejects() {
    let _guard = LOCKOUT_SERIAL.lock().await;
    let (_file, state) = state();
    lock_ip("203.0.113.20");
    for (name, body) in [
        ("unknown action", r#"{"action":"flush","ip":"203.0.113.20"}"#),
        ("missing ip", r#"{"action":"unlock"}"#),
        ("empty ip", r#"{"action":"unlock","ip":"  "}"#),
        ("invalid JSON", "{not json"),
    ] {
        let rec = call(&state, "POST", "/api/security/lockouts", Some(body)).await;
        assert_eq!(rec.status, 400, "{name}: {}", rec.text());
    }
    assert!(busbar_auth::login_locked("203.0.113.20", SystemTime::now()).is_some(), "a rejected unlock must not clear the bucket");
    busbar_auth::clear_login_lockout("203.0.113.20");
}

// go: internal/handlers/dashboard/security_test.go::TestHandleUnlockLoginLockoutUnknownIPIsIdempotent
#[tokio::test]
async fn unlock_login_lockout_unknown_ip_is_idempotent() {
    let (_file, state) = state();
    let rec = call(
        &state,
        "POST",
        "/api/security/lockouts",
        Some(r#"{"action":"unlock","ip":"203.0.113.99"}"#),
    )
    .await;
    assert_eq!(rec.status, 200, "{}", rec.text());
}
