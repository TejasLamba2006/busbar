use super::*;
use crate::test_support::test_state;
use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};
use axum::{body::Bytes, extract::State, http::StatusCode};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

async fn status(response: Response) -> StatusCode {
    response.status()
}

// go: internal/handlers/oauth/special_test.go::TestHandleCursorImport_validation
#[tokio::test]
async fn cursor_import_rejects_invalid_credentials_and_dpop_keys() {
    let (state, _dir) = test_state();
    let good = "y".repeat(60);
    let machine = "12345678-1234-1234-1234-123456789012";
    for (payload, expected) in [
        (r#"{}"#.to_owned(), StatusCode::BAD_REQUEST),
        (
            r#"{"accessToken":"abc","machineId":"12345678-1234-1234-1234-123456789012"}"#
                .to_owned(),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(r#"{{"accessToken":"{good}","machineId":"nope"}}"#),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(
                r#"{{"accessToken":"cursor-safe-storage:v1:djEwabc","machineId":"{machine}"}}"#
            ),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(
                r#"{{"accessToken":"{good}","machineId":"{machine}","refreshToken":"not-a-session-rt"}}"#
            ),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(
                r#"{{"accessToken":"{good}","machineId":"{machine}","refreshToken":"session_rt_x"}}"#
            ),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(
                r#"{{"accessToken":"{good}","machineId":"{machine}","refreshToken":"session_rt_x","dpopJwk":{{"kty":"oct"}}}}"#
            ),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(r#"{{"accessToken":"{good}","machineId":"{machine}"}}"#),
            StatusCode::OK,
        ),
    ] {
        assert_eq!(
            status(cursor_import(State(state.clone()), Bytes::from(payload.clone())).await).await,
            expected,
            "{payload}"
        );
    }
}

// go: internal/handlers/oauth/special_test.go::TestHandleKimchiExchange_validation
#[tokio::test]
async fn kimchi_exchange_rejects_missing_token() {
    let (state, _dir) = test_state();
    assert_eq!(
        status(kimchi_exchange(State(state), Bytes::from_static(b"{}")).await).await,
        StatusCode::BAD_REQUEST
    );
}

// go: internal/handlers/oauth/special_test.go::TestHandleGitlabPAT_validation
#[tokio::test]
async fn gitlab_pat_rejects_missing_credentials() {
    let (state, _dir) = test_state();
    assert_eq!(
        status(gitlab_pat(State(state), Bytes::from_static(b"{}")).await).await,
        StatusCode::BAD_REQUEST
    );
}

// go: internal/handlers/oauth/special_test.go::TestHandleIflowCookie_validation
#[tokio::test]
async fn iflow_cookie_rejects_cookie_without_bxauth() {
    let (state, _dir) = test_state();
    assert_eq!(
        status(iflow_cookie(State(state), Bytes::from_static(br#"{"cookie":"nope"}"#)).await).await,
        StatusCode::BAD_REQUEST
    );
}

// go: internal/handlers/oauth/special_gitlab_test.go::TestHandleGitlabPAT_RejectsInvalidBaseURL
#[tokio::test]
async fn gitlab_pat_rejects_invalid_base_urls_before_network_access() {
    let (state, _dir) = test_state();
    for base_url in [
        "://invalid",
        "http://bad\u{7f}host",
        "file:///etc/passwd",
        "https://",
        "ftp://gitlab.example",
    ] {
        let payload = serde_json::json!({"token":"glpat-test","baseUrl":base_url}).to_string();
        let response = gitlab_pat(State(state.clone()), Bytes::from(payload.clone())).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{base_url:?}");
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert!(
            String::from_utf8_lossy(&body).contains("invalid GitLab baseUrl"),
            "{base_url:?}: {body:?}"
        );
    }
}

// go: internal/handlers/oauth/special_gitlab_test.go::TestHandleGitlabPAT_AllowsValidSelfHostedBaseURL
#[tokio::test]
async fn gitlab_pat_accepts_valid_self_hosted_url_and_surfaces_auth_status() {
    use axum::{Router, routing::get};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let hits = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&hits);
    let upstream = Router::new().route(
        "/api/v4/user",
        get(move |headers: axum::http::HeaderMap| {
            let hits = Arc::clone(&observed);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                assert_eq!(headers["private-token"], "glpat-test");
                (
                    StatusCode::UNAUTHORIZED,
                    axum::Json(serde_json::json!({"message":"401 Unauthorized"})),
                )
            }
        }),
    );
    let base = crate::test_support::serve(upstream).await;
    let (mut state, _dir) = test_state();
    state.http = reqwest::Client::new();
    let payload =
        serde_json::json!({"token":"glpat-test","baseUrl":format!("{base}/")}).to_string();
    let response = gitlab_pat(State(state), Bytes::from(payload)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn mimo_callback_decoder_rejects_bad_verifiers_and_missing_payloads() {
    assert!(mimo_decrypt_callback("mimo-x25519:!!!", "u").is_err());
    assert!(mimo_decrypt_callback("wrong-prefix", "u").is_err());
    assert!(mimo_decrypt_callback("mimo-x25519:AA", "u").is_err());
}

// go: internal/handlers/oauth/special_test.go::TestMimoDecryptRoundTrip
#[test]
fn mimo_callback_decrypts_platform_ecdh_aes_gcm_payload() {
    let private = StaticSecret::from([7u8; 32]);
    let public = PublicKey::from(&private);
    let ephemeral = StaticSecret::from([11u8; 32]);
    let ephemeral_public = PublicKey::from(&ephemeral);
    let shared = ephemeral.diffie_hellman(&public);
    let key = Sha256::digest(shared.as_bytes());
    let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
    let nonce = [1u8; 12];
    let encrypted = cipher
        .encrypt(
            (&nonce).into(),
            br#"{"uid":"u1","sk":"sk-test-123"}"#.as_slice(),
        )
        .unwrap();
    let raw = [
        nonce.as_slice(),
        ephemeral_public.as_bytes(),
        encrypted.as_slice(),
    ]
    .concat();
    let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
    let private_der = [
        X25519_PKCS8_PREFIX.as_slice(),
        private.to_bytes().as_slice(),
    ]
    .concat();
    let verifier = format!(
        "{MIMO_VERIFIER_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(private_der)
    );
    let result = mimo_decrypt_callback(
        &verifier,
        &format!("http://localhost/?u={}", urlencoding::encode(&encoded)),
    )
    .unwrap();
    assert_eq!(result.uid, "u1");
    assert_eq!(result.sk, "sk-test-123");
}

// go: internal/handlers/oauth/special_test.go::TestMimoRoundTrip
#[tokio::test]
async fn mimo_authorize_includes_platform_key_parameters() {
    use axum::{extract::Query, http::HeaderMap};
    let response = mimo_authorize(
        Query(std::collections::HashMap::new()),
        HeaderMap::new(),
        "/authorize".parse().unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 16_384)
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        result["url"]
            .as_str()
            .unwrap()
            .contains("platform.xiaomimimo.com/authorize")
    );
    assert!(result["url"].as_str().unwrap().contains("pk="));
    assert!(result["url"].as_str().unwrap().contains("kn=mimocode"));
    assert!(
        result["codeVerifier"]
            .as_str()
            .unwrap()
            .starts_with("mimo-x25519:")
    );
}

// go: internal/handlers/oauth/remaining_seal_test.go::TestSaveSpecialConnection_SealsCredentialsAcrossUpdate
#[tokio::test]
async fn special_connection_stays_sealed_across_update() {
    let (state, _dir) = test_state();
    crate::test_support::with_vault(&state);
    let data = |access: &str, refresh: &str| {
        serde_json::Map::from_iter([
            ("apiKey".to_owned(), json!(access)),
            ("accessToken".to_owned(), json!(access)),
            ("refreshToken".to_owned(), json!(refresh)),
        ])
    };
    let (tok1, rt1) = ("special-at-secret-1", "special-rt-secret-1");
    let response = save_special(&state, "qwen", "qwen-spec-test", "Initial Special", "spec@example.com", &data(tok1, rt1)).await;
    assert_eq!(response.status(), StatusCode::OK);
    crate::test_support::assert_sealed(&state, "qwen-spec-test", &[tok1, rt1]);

    let (tok2, rt2) = ("special-at-secret-2", "special-rt-secret-2");
    let response = save_special(&state, "qwen", "qwen-spec-test", "Updated Special", "spec@example.com", &data(tok2, rt2)).await;
    assert_eq!(response.status(), StatusCode::OK);
    crate::test_support::assert_sealed(&state, "qwen-spec-test", &[tok2, rt2]);
    let row = state.repo.get_provider_connection_by_id("qwen-spec-test").unwrap().unwrap();
    assert_eq!(row.name.as_deref(), Some("Updated Special"));
}

// go: internal/handlers/oauth/kimchi_dual_auth_test.go::TestKimchiExchangeRejectsEmptyToken
#[tokio::test]
async fn kimchi_exchange_refuses_an_empty_token_with_a_400_naming_the_field() {
    let (state, _dir) = test_state();
    let response = kimchi_exchange(State(state), Bytes::from_static(b"{}")).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&body).contains("token"),
        "the error must name the missing field, got {body:?}"
    );
}

// go: internal/handlers/oauth/kimchi_dual_auth_test.go::TestKimchiAuthorizeURLPointsAtAppHost
#[tokio::test]
async fn kimchi_authorize_points_at_the_app_host_with_a_browser_token_flow() {
    use axum::{extract::Query, http::HeaderMap};
    let response = kimchi_authorize(
        Query(std::collections::HashMap::new()),
        HeaderMap::new(),
        "/api/oauth/kimchi/authorize".parse().unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 16_384)
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("app.kimchi.dev/cli-auth"), "{body}");
    assert!(body.contains("browser_token"), "{body}");
}

// go: internal/handlers/oauth/oauth_error_wrap_test.go::TestOAuthDecodeErrorsWrapCause
#[test]
fn mimo_decode_errors_keep_their_cause() {
    use std::error::Error;
    let Err(failure) = mimo_decrypt_callback("mimo-x25519:!!!", "u") else {
        panic!("mimo_decrypt_callback accepted invalid base64");
    };
    assert!(
        failure
            .source()
            .is_some_and(|cause| cause.is::<base64::DecodeError>()),
        "mimo verifier error = {failure}, want a wrapped base64::DecodeError"
    );
}
