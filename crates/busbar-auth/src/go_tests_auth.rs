use super::*;
use axum::{body::Body, http::Request};
use std::{
    sync::MutexGuard,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub(super) fn isolated_login_tests() -> MutexGuard<'static, ()> {
    let guard = TEST_LOCK.lock().expect("auth test lock");
    LOGIN_ATTEMPTS.lock().expect("login attempts lock").clear();
    guard
}

// go: internal/auth/session_test.go::TestSignVerifyRoundTrip
#[test]
fn sign_verify_round_trip() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000);
    let token = sign_session("test-secret", now, TOKEN_TTL, 0, "").expect("sign");
    assert!(verify_session(&token, "test-secret", now).is_some());
    assert!(verify_session(&token, "wrong-secret", now).is_none());
}

// go: internal/auth/session_test.go::TestVerifyRejectsBadInput
#[test]
fn verify_rejects_bad_input() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000);
    let valid = sign_session("test-secret", now, TOKEN_TTL, 0, "").expect("sign");
    for token in ["", "not-a-jwt", "aaa.bbb.ccc", &valid[..valid.len() - 4]] {
        assert!(verify_session(token, "test-secret", now).is_none());
    }
    assert!(verify_session(&valid, "", now).is_none());
    assert!(verify_session(&format!("{valid}x"), "test-secret", now).is_none());
}

// go: internal/auth/session_test.go::TestVerifyRejectsExpired
#[test]
fn verify_rejects_expired() {
    let now = SystemTime::now();
    let issued = now - Duration::from_secs(25 * 60 * 60);
    let token = sign_session("test-secret", issued, TOKEN_TTL, 0, "").expect("sign");
    assert!(verify_session(&token, "test-secret", now).is_none());
}

// go: internal/auth/session_test.go::TestSessionValidReadsCookie
#[test]
fn session_claim_extraction_reads_cookie() {
    let token =
        sign_session("session-test-secret", SystemTime::now(), TOKEN_TTL, 0, "").expect("sign");
    assert!(extract_claims_for_cookie("other=value", "session-test-secret").is_none());
    assert!(
        extract_claims_for_cookie(&format!("auth_token={token}tamper"), "session-test-secret")
            .is_none()
    );
    assert!(
        extract_claims_for_cookie(
            &format!("other=value; auth_token={token}"),
            "session-test-secret"
        )
        .is_some()
    );
}

// go: internal/auth/session_test.go::TestLoginLimiterLocksAfterFiveFails
#[test]
fn login_limiter_locks_after_five_fails() {
    let _guard = isolated_login_tests();
    let now = UNIX_EPOCH + Duration::from_secs(10_000);
    for remaining in (1..=4).rev() {
        assert_eq!(record_login_failure("go-session-lockout", now), remaining);
        assert_eq!(login_locked("go-session-lockout", now), None);
    }
    record_login_failure("go-session-lockout", now);
    assert!(login_locked("go-session-lockout", now).is_some());
    record_login_success("go-session-lockout");
    assert_eq!(login_locked("go-session-lockout", now), None);
}

// go: internal/auth/session_test.go::TestLoginClientIPIgnoresSpoofedHeaders
#[test]
fn login_client_ip_ignores_spoofed_headers() {
    let peer: std::net::SocketAddr = "203.0.113.50:12345".parse().expect("socket address");
    let mut request = Request::new(Body::empty());
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(peer));
    request
        .headers_mut()
        .insert("x-forwarded-for", "203.0.113.9".parse().expect("header"));
    request
        .headers_mut()
        .insert("x-9r-real-ip", "203.0.113.9".parse().expect("header"));
    assert_eq!(login_client_ip(&request), "203.0.113.50");
}

// go: internal/auth/session_test.go::TestLoginClientIP_DirectRemoteAddr
#[test]
fn login_client_ip_uses_connected_peer() {
    let peer: std::net::SocketAddr = "172.17.0.1:45678".parse().expect("socket address");
    let mut request = Request::new(Body::empty());
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(peer));
    assert_eq!(login_client_ip(&request), "172.17.0.1");
}

// go: internal/auth/session_test.go::TestCLITokenRoundTrip
#[test]
fn cli_token_round_trip() {
    let token = derive_cli_token("machine", "secret");
    assert!(!token.is_empty());
    assert!(valid_cli_token(
        &token,
        &derive_cli_token("machine", "secret")
    ));
    assert!(!valid_cli_token("bogus-token-value!!", &token));
    assert!(!valid_cli_token("", &token));
}

// go: internal/auth/session_test.go::TestLoginLimiter_BoundedUnderScan
#[test]
fn login_limiter_is_bounded_under_scan() {
    let _guard = isolated_login_tests();
    let now = UNIX_EPOCH + Duration::from_secs(20_000);
    for i in 0..3 * MAX_LOGIN_BUCKETS {
        record_login_failure(&format!("scan-{i}"), now);
    }
    assert!(LOGIN_ATTEMPTS.lock().expect("login attempts lock").len() <= MAX_LOGIN_BUCKETS);
}

// go: internal/auth/session_test.go::TestSessionTTLValue
#[test]
fn session_ttl_values_match_dashboard_options() {
    for (value, expected) in [
        ("15m", Duration::from_secs(900)),
        ("1h", Duration::from_secs(3600)),
        ("24h", TOKEN_TTL),
        ("7d", Duration::from_secs(7 * 24 * 3600)),
        ("never", Duration::ZERO),
    ] {
        assert_eq!(session_ttl_value(value), Some(expected));
    }
    assert_eq!(session_ttl_value("30m"), None);
    assert_eq!(
        session_ttl_from_settings(&serde_json::Map::new()),
        TOKEN_TTL
    );
    assert_eq!(
        session_ttl_from_settings(&serde_json::Map::from_iter([(
            "sessionTimeout".into(),
            serde_json::json!("nonsense")
        )])),
        TOKEN_TTL
    );
    assert_eq!(
        session_ttl_from_settings(&serde_json::Map::from_iter([(
            "sessionTimeout".into(),
            serde_json::json!("never")
        )])),
        Duration::ZERO
    );
}

// go: internal/auth/session_test.go::TestNeverTokenHasNoExpiry
#[test]
fn never_token_has_no_expiry() {
    let now = SystemTime::now();
    let token = sign_session(
        "test-secret",
        now - Duration::from_secs(365 * 24 * 3600),
        Duration::ZERO,
        0,
        "",
    )
    .expect("sign");
    assert_eq!(
        verify_session(&token, "test-secret", now)
            .expect("never token")
            .exp,
        0
    );
}

// go: internal/auth/session_test.go::TestSetCookieUsesConfiguredLifetime
#[test]
fn set_cookie_uses_configured_lifetime() {
    assert!(session_cookie("token", Duration::from_secs(900), false).contains("Max-Age=900"));
    assert!(
        session_cookie("token", Duration::ZERO, false)
            .contains(&format!("Max-Age={}", NEVER_SESSION_MAX_AGE.as_secs()))
    );
}

// go: internal/auth/totp_test.go::TestTotpCodeRfc6238Vectors
#[test]
fn totp_code_matches_rfc6238_vectors() {
    let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    for (time, expected) in [
        (59, "287082"),
        (1_111_111_109, "081804"),
        (1_234_567_890, "005924"),
        (2_000_000_000, "279037"),
    ] {
        assert_eq!(totp_code_at(secret, time).as_deref(), Some(expected));
    }
}

// go: internal/auth/totp_test.go::TestTotpCodeAcceptsLowercaseAndUnpaddedSecrets
#[test]
fn totp_code_accepts_lowercase_and_unpadded_secrets() {
    let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    for value in [
        secret.to_owned(),
        secret.to_ascii_lowercase(),
        format!("{}{}", secret[..16].to_ascii_lowercase(), &secret[16..]),
    ] {
        assert_eq!(totp_code_at(&value, 59).as_deref(), Some("287082"));
    }
}

// go: internal/auth/totp_test.go::TestVerifyTotpWindowAndShape
#[test]
fn verify_totp_window_and_shape() {
    let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    let now = 2_000_000_000;
    let current = totp_code_at(secret, now).expect("current TOTP");
    assert!(verify_totp(secret, &current, now));
    for timestamp in [now - 30, now + 30] {
        let adjacent = totp_code_at(secret, timestamp).expect("adjacent TOTP");
        assert!(verify_totp(secret, &adjacent, now));
    }
    let stale = totp_code_at(secret, now - 60).expect("stale TOTP");
    assert!(!verify_totp(secret, &stale, now));
    for invalid in ["", "28708", "2870827", "28708a", "000000"] {
        assert!(!verify_totp(secret, invalid, now));
    }
    assert!(verify_totp(secret, &format!("  {current}  "), now));
    assert!(!verify_totp("JBSWY3DPEHP3KCP", &current, now));
    assert!(!verify_totp("not-base32!!", "287082", now));
}
