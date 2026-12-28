use super::cursor_session;
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::KeyPair;
use serde_json::{Map, json};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
#[allow(clippy::type_complexity, reason = "test endpoint records request headers and bytes together")]
struct Seen(Arc<Mutex<Option<(HeaderMap, Vec<u8>)>>>);

async fn endpoint(
    State(seen): State<Seen>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    *seen.0.lock().unwrap() = Some((headers, body.to_vec()));
    (StatusCode::OK,r#"{"access_token":"a.b.c","refresh_token":"session_rt_next","expires_in":120,"token_type":"DPoP"}"#.into())
}

/// A fresh P-256 DPoP key as a private JWK plus its uncompressed public point (`0x04 || X || Y`).
fn test_jwk() -> (serde_json::Value, Vec<u8>) {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(
        &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        &rng,
    )
    .unwrap();
    let private = ring::signature::EcdsaKeyPair::from_pkcs8(
        &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        pkcs8.as_ref(),
        &rng,
    )
    .unwrap();
    let public = private.public_key().as_ref().to_vec();
    let scalar = pkcs8
        .as_ref()
        .windows(2)
        .position(|window| window == [0x04, 0x20])
        .map(|start| pkcs8.as_ref()[start + 2..start + 34].to_vec())
        .unwrap();
    let jwk = json!({"kty":"EC","crv":"P-256","x":URL_SAFE_NO_PAD.encode(&public[1..33]),"y":URL_SAFE_NO_PAD.encode(&public[33..65]),"d":URL_SAFE_NO_PAD.encode(scalar)});
    (jwk, public)
}

fn verifies(public: &[u8], signing_input: &str, signature: &[u8]) -> bool {
    ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, public)
        .verify(signing_input.as_bytes(), signature)
        .is_ok()
}

// go: internal/proxy/executor/cursor_session_test.go::TestCursorSignDpopProof
#[test]
fn cursor_dpop_proof_binds_the_post_target_and_verifies() {
    let (jwk, public) = test_jwk();
    let endpoint = "https://api2.cursor.sh/oauth/token";
    let now = 1_700_000_000;
    let proof = cursor_session::sign_proof(
        endpoint,
        jwk["x"].as_str().unwrap(),
        jwk["y"].as_str().unwrap(),
        jwk["d"].as_str().unwrap(),
        now,
    )
    .unwrap();
    let parts = proof.split('.').collect::<Vec<_>>();
    assert_eq!(parts.len(), 3, "proof has {} parts, want 3", parts.len());
    let header: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header["typ"], "dpop+jwt");
    assert_eq!(header["alg"], "ES256");
    assert_eq!(header["jwk"]["x"], jwk["x"]);
    assert_eq!(header["jwk"]["y"], jwk["y"]);
    assert_eq!(header["jwk"]["kty"], "EC");
    assert!(header["jwk"].get("d").is_none(), "header jwk = {}, want the public members only", header["jwk"]);
    let claims: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(claims["htm"], "POST");
    assert_eq!(claims["htu"], endpoint);
    assert_eq!(claims["iat"], now);
    assert!(!claims["jti"].as_str().unwrap_or_default().is_empty());
    let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
    assert_eq!(signature.len(), 64, "signature length, want the raw R||S form");
    assert!(
        verifies(&public, &format!("{}.{}", parts[0], parts[1]), &signature),
        "signature does not verify against the proof's public key"
    );
}

// go: internal/proxy/executor/cursor_session_test.go::TestCursorRefreshSession
#[tokio::test]
async fn cursor_session_refresh_sends_dpop_and_rotates_credentials() {
    let seen = Seen(Arc::new(Mutex::new(None)));
    let app = Router::new()
        .route("/token", post(endpoint))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let (jwk, public) = test_jwk();
    let connection = Map::from_iter([
        ("refreshToken".into(), json!("session_rt_refresh")),
        ("dpopJwk".into(), jwk),
    ]);
    let before = chrono::Utc::now().timestamp();
    let result = cursor_session::refresh(
        &reqwest::Client::new(),
        &format!("http://{address}/token"),
        &connection,
    )
    .await
    .unwrap();
    let after = chrono::Utc::now().timestamp();
    assert_eq!(result.access_token, "a.b.c");
    assert_eq!(result.refresh_token.as_deref(), Some("session_rt_next"));
    // expires_in 120 from the response; the DPoP token type has no field on the refreshed token.
    let expires_at = result.expires_at.expect("expiry");
    assert!((before + 120..=after + 120).contains(&expires_at), "expires_at = {expires_at}");
    let (headers, body) = seen.0.lock().unwrap().take().unwrap();
    assert!(headers.get("authorization").is_none(), "want the DPoP proof only");
    let proof = headers["dpop"].to_str().unwrap();
    let parts = proof.split('.').collect::<Vec<_>>();
    assert_eq!(parts.len(), 3);
    assert!(
        String::from_utf8(URL_SAFE_NO_PAD.decode(parts[0]).unwrap())
            .unwrap()
            .contains("dpop+jwt")
    );
    assert!(
        String::from_utf8(URL_SAFE_NO_PAD.decode(parts[1]).unwrap())
            .unwrap()
            .contains(&format!("\"htu\":\"http://{address}/token\""))
    );
    let body = String::from_utf8(body).unwrap();
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["grant_type"], "refresh_token");
    assert_eq!(body["refresh_token"], "session_rt_refresh");
    let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
    assert!(
        verifies(&public, &format!("{}.{}", parts[0], parts[1]), &signature),
        "the refresh request's DPoP signature does not verify"
    );
    task.abort();
}

// go: internal/proxy/executor/cursor_session_test.go::TestCursorRefreshSessionFailures
#[tokio::test]
async fn cursor_refresh_failures_cover_plain_token_missing_key_and_upstream_error() {
    // A non-session_rt_ token is not refreshable here (Go returns nil/nil; the Rust refresher
    // refuses it outright, as the Go oauth layer does around that nil).
    let (jwk, _) = test_jwk();
    let plain = Map::from_iter([
        ("refreshToken".into(), json!("plain_refresh")),
        ("dpopJwk".into(), jwk.clone()),
    ]);
    assert!(
        cursor_session::refresh(&reqwest::Client::new(), "http://127.0.0.1:1/token", &plain)
            .await
            .is_err()
    );
    // Missing DPoP key.
    let missing = Map::from_iter([("refreshToken".into(), json!("session_rt_x"))]);
    assert!(
        cursor_session::refresh(&reqwest::Client::new(), "http://127.0.0.1:1/token", &missing)
            .await
            .is_err(),
        "a missing DPoP key must fail"
    );
    // Upstream error body.
    let app = Router::new().route(
        "/token",
        post(|| async { (StatusCode::BAD_REQUEST, r#"{"error":"invalid_grant"}"#) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let connection = Map::from_iter([
        ("refreshToken".into(), json!("session_rt_x")),
        ("dpopJwk".into(), jwk),
    ]);
    assert!(
        cursor_session::refresh(
            &reqwest::Client::new(),
            &format!("http://{address}/token"),
            &connection,
        )
        .await
        .is_err(),
        "a 400 from the token endpoint must fail"
    );
    task.abort();
}

#[tokio::test]
async fn cursor_refresh_rejects_non_session_tokens_and_missing_dpop_key() {
    let client = reqwest::Client::new();
    let endpoint = "http://127.0.0.1:1/token";
    let invalid = Map::from_iter([("refreshToken".into(), json!("plain-refresh"))]);
    assert!(
        cursor_session::refresh(&client, endpoint, &invalid)
            .await
            .is_err()
    );
    let missing = Map::from_iter([("refreshToken".into(), json!("session_rt_refresh"))]);
    assert!(
        cursor_session::refresh(&client, endpoint, &missing)
            .await
            .is_err()
    );
}
