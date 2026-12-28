use super::{MintError, PENDING, PendingMint, TTL, account_email, mint_key, pending_get};
use crate::flows::device::device_start::TEST_ENDPOINTS;
use crate::test_support::{serve, test_state};
use axum::{Router, http::StatusCode};
use base64::Engine;
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

fn store(code: &str, created: Instant) {
    PENDING.lock().unwrap().insert(
        code.to_owned(),
        PendingMint {
            token: "tok123".into(),
            created,
            attempts: 0,
        },
    );
}

// go: internal/handlers/oauth/muse_device_test.go::TestMusePendingMintGet_roundtrip
#[test]
fn pending_mint_roundtrips() {
    let code = "test-device-code-roundtrip";
    store(code, Instant::now());
    let found = pending_get(code).expect("expected stored entry to be found");
    assert_eq!(found.token, "tok123");
    PENDING.lock().unwrap().remove(code);
}

// go: internal/handlers/oauth/muse_device_test.go::TestMusePendingMintGet_expired
#[test]
fn expired_pending_mint_is_dropped_on_read() {
    let code = "test-device-code-expired";
    store(
        code,
        Instant::now() - TTL - Duration::from_secs(60),
    );
    assert!(pending_get(code).is_none(), "expected expired entry to be dropped");
    assert!(
        !PENDING.lock().unwrap().contains_key(code),
        "expected expired entry to be deleted on read"
    );
}

// go: internal/handlers/oauth/muse_device_test.go::TestMusePendingMintGet_missing
#[test]
fn unknown_pending_mint_is_a_miss() {
    assert!(pending_get("test-device-code-no-such").is_none());
}

// go: internal/handlers/oauth/muse_device_test.go::TestMuseAccountEmail_prefersMintResponse
#[test]
fn account_email_prefers_the_mint_response() {
    let key = json!({"user_email": "User@Example.COM"});
    assert_eq!(
        account_email(key.as_object().unwrap(), "not-a-jwt"),
        "user@example.com"
    );
}

// go: internal/handlers/oauth/muse_device_test.go::TestMuseAccountEmail_fallsBackToAccountTokenClaims
#[test]
fn account_email_falls_back_to_account_token_claims() {
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"email":"Fallback@Example.com"}"#);
    let token = format!("header.{payload}.sig");
    assert_eq!(account_email(&Map::new(), &token), "fallback@example.com");
}

// go: internal/handlers/oauth/muse_device_test.go::TestMuseAccountEmail_empty
#[test]
fn account_email_is_empty_without_any_source() {
    assert_eq!(account_email(&Map::new(), "not-a-jwt"), "");
}

// go: internal/handlers/oauth/muse_device_test.go::TestErrMuseMintTransient_wrapping
#[test]
fn transient_mint_failures_stay_distinguishable() {
    let wrapped = MintError::Transient("Muse Code key mint failed (…): boom".into());
    assert!(wrapped.is_transient());
    let shown = wrapped.to_string();
    assert!(
        shown.contains("transient mint failure") && shown.contains("boom"),
        "{shown}"
    );
    assert!(!MintError::Permanent("plain failure".into()).is_transient());
}

/// Go checks the subscription envelope on a 200 answer, not on the error statuses.
#[tokio::test]
async fn an_inactive_subscription_on_a_200_answer_is_a_permanent_failure() {
    let upstream = serve(Router::new().fallback(|| async {
        (
            StatusCode::OK,
            axum::Json(json!({"api_key": "k", "is_subs_active": false})),
        )
    }))
    .await;
    let (state, _dir) = test_state();
    let failure: Result<Map<String, Value>, MintError> = TEST_ENDPOINTS
        .scope(vec![("https://api.meta.ai", upstream)], async {
            mint_key(&state, "account-token").await
        })
        .await;
    match failure {
        Err(MintError::Permanent(message)) => assert!(message.contains("inactive"), "{message}"),
        other => panic!("expected a permanent inactive-subscription failure, got {other:?}"),
    }
}
