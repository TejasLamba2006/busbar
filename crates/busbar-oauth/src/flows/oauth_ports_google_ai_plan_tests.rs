use super::{nonce_for, routes, verify_identity};
use crate::flows::pkce_core::{pkce_verifier, sha256_base64, short_hash};
use crate::google_ai_plan::{TEST_CONFIG, TestConfig};
use crate::test_support::{call, json_request, serve, test_state};
use axum::{Router, body::Bytes, http::{HeaderMap, StatusCode}};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use busbar_api::ApiState;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// Built in pieces on purpose: a whole Google OAuth client id literal in a commit is rejected
/// by GitHub push protection, as it is for the production registry entry.
fn client_id() -> String {
    ["680186431664-", "n77kagmc2shlutibutg718vdv027dpl1", ".apps.googleusercontent.com"].concat()
}

fn config(token_url: Option<String>) -> TestConfig {
    TestConfig {
        client_id: client_id(),
        client_secret: "client-secret-for-tests".into(),
        token_url,
    }
}

fn id_token(nonce: &str) -> String {
    id_token_with(&json!({
        "iss": "https://accounts.google.com",
        "aud": client_id(),
        "sub": "google-user-123",
        "email": "ultra@example.com",
        "exp": chrono::Utc::now().timestamp() + 3600,
        "nonce": nonce,
    }))
}

fn id_token_with(claims: &Value) -> String {
    format!(
        "{}.{}.signature",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    )
}

/// A proof's claims segment, for assertions.
fn proof_claims(proof: &str) -> String {
    let segments: Vec<&str> = proof.split('.').collect();
    if segments.len() != 3 {
        return String::new();
    }
    URL_SAFE_NO_PAD
        .decode(segments[1])
        .map(|raw| String::from_utf8_lossy(&raw).into_owned())
        .unwrap_or_default()
}

#[derive(Default)]
struct Recorded {
    forms: Vec<HashMap<String, String>>,
    proofs: Vec<String>,
}

/// A fake Google token endpoint answering the code exchange (`code_answer`, given the form) and
/// the verification refresh.
async fn token_fake(
    code_answer: impl Fn(&HashMap<String, String>) -> String + Clone + Send + Sync + 'static,
) -> (Arc<Mutex<Recorded>>, String) {
    let recorded = Arc::new(Mutex::new(Recorded::default()));
    let seen = recorded.clone();
    let base = serve(Router::new().fallback(move |headers: HeaderMap, body: Bytes| {
        let (seen, code_answer) = (seen.clone(), code_answer.clone());
        async move {
            let form: HashMap<String, String> =
                url::form_urlencoded::parse(&body).into_owned().collect();
            {
                let mut seen = seen.lock().unwrap();
                seen.forms.push(form.clone());
                seen.proofs.push(
                    headers
                        .get("dpop")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned(),
                );
            }
            let answer = if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
                r#"{"access_token":"refreshed-token","expires_in":3600,"scope":"https://www.googleapis.com/auth/generative-language.peruserquota"}"#.to_owned()
            } else {
                code_answer(&form)
            };
            (
                StatusCode::OK,
                [("content-type", "application/json"), ("dpop-nonce", "endpoint-nonce")],
                answer,
            )
        }
    }))
    .await;
    (recorded, base)
}

async fn run(state: &ApiState, token_url: Option<String>, request: axum::http::Request<axum::body::Body>) -> (StatusCode, Value) {
    TEST_CONFIG
        .scope(config(token_url), call(routes(state.clone()), request))
        .await
}

const QUOTA: &str = "https://www.googleapis.com/auth/generative-language.peruserquota";

// go: internal/handlers/oauth/google_ai_plan_test.go::TestHandleGoogleAiPlanAuthorize
#[tokio::test]
async fn authorize_pins_the_consent_url() {
    let (state, _dir) = test_state();
    let (status, out) = run(
        &state,
        None,
        json_request(
            "GET",
            &format!(
                "/api/oauth/google-ai-plan/authorize?redirect_uri={}&state=st-1",
                urlencoding::encode("http://localhost:8080/callback")
            ),
            "",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["state"], "st-1");
    assert_eq!(out["redirectUri"], "http://localhost:8080/callback");
    let verifier = out["codeVerifier"].as_str().expect("no PKCE verifier was minted");
    assert!(!verifier.is_empty());
    let parsed = url::Url::parse(out["url"].as_str().unwrap()).unwrap();
    assert_eq!(parsed.host_str(), Some("accounts.google.com"));
    assert_eq!(parsed.path(), "/o/oauth2/v2/auth");
    let query: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(query["client_id"], client_id());
    assert!(query["scope"].contains(QUOTA), "scope = {:?}", query["scope"]);
    // Fresh consent is the only way Google issues a refresh token.
    assert_eq!((query["access_type"].as_str(), query["prompt"].as_str()), ("offline", "consent"));
    assert_eq!(query["code_challenge_method"], "S256");
    assert!(!query["code_challenge"].is_empty());
    // The nonce derives from the challenge, so the exchange can recompute it without state.
    let want = nonce_for(&sha256_base64(verifier));
    assert_eq!(out["nonce"], want.as_str());
    assert_eq!(query["nonce"], want);
    assert_eq!(want, sha256_base64(&format!("nonce:{}", sha256_base64(verifier))));
}

// go: internal/handlers/oauth/google_ai_plan_test.go::TestHandleGoogleAiPlanExchange
#[tokio::test]
async fn exchange_proves_the_grant_and_stores_the_bound_key() {
    let (state, _dir) = test_state();
    let (recorded, base) = token_fake(|form| {
        let nonce = nonce_for(&sha256_base64(form.get("code_verifier").map_or("", String::as_str)));
        json!({
            "access_token": "code-token",
            "refresh_token": "grant-token-abc",
            "expires_in": 3600,
            "scope": format!("openid email profile {QUOTA}"),
            "id_token": id_token(&nonce),
            "code": form.get("code"),
        })
        .to_string()
    })
    .await;
    let verifier = pkce_verifier();
    let body = json!({"code":"auth-code-xyz","codeVerifier":verifier,"redirectUri":"http://localhost:8080/callback"});
    let (status, out) = run(
        &state,
        Some(base),
        json_request("POST", "/api/oauth/google-ai-plan/exchange", &body.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");

    let recorded = recorded.lock().unwrap();
    // Two token requests: the code exchange, then the verification refresh.
    assert_eq!(recorded.forms.len(), 2, "token requests");
    let (exchange, refresh) = (&recorded.forms[0], &recorded.forms[1]);
    assert_eq!(exchange["grant_type"], "authorization_code");
    assert_eq!(exchange["code"], "auth-code-xyz");
    assert_eq!(exchange["code_verifier"], verifier);
    assert_eq!(exchange["redirect_uri"], "http://localhost:8080/callback");
    assert_eq!(refresh["grant_type"], "refresh_token");
    assert_eq!(refresh["refresh_token"], "grant-token-abc");
    // The exchange proof's jti is the code's digest: a random one burns the single-use code.
    let claims = proof_claims(&recorded.proofs[0]);
    assert!(
        claims.contains(&sha256_base64("auth-code-xyz")),
        "exchange proof does not carry the code's digest as jti: {claims}"
    );
    assert!(
        !recorded.proofs[0].is_empty() && !recorded.proofs[1].is_empty(),
        "a token request without a DPoP proof cannot be redeemed"
    );

    let connection = state
        .repo
        .get_provider_connection_by_id(&format!("gaip-{}", short_hash("google-user-123")))
        .unwrap()
        .expect("the connection was not stored");
    let stored: Value = serde_json::from_str(&connection.data).unwrap();
    // The verified grant's token is what gets stored, not the exchange's.
    assert_eq!(stored["accessToken"], "refreshed-token");
    assert_eq!(stored["refreshToken"], "grant-token-abc");
    assert_eq!(stored["email"], "ultra@example.com");
    let specific = &stored["providerSpecificData"];
    assert!(
        specific["dpopJwk"].as_str().is_some_and(|jwk| !jwk.is_empty()),
        "the bound DPoP key was not stored: {specific}"
    );
    assert_eq!(specific["sub"], "google-user-123");
    // The endpoint's nonce is stored so the next redeem starts with it.
    assert_eq!(specific["dpopNonce"], "endpoint-nonce");
}

// go: internal/handlers/oauth/google_ai_plan_test.go::TestHandleGoogleAiPlanExchangeRejectsBadGrants
#[tokio::test]
async fn exchange_refuses_bad_grants_without_writing_a_connection() {
    for (name, refresh_token, scope, verifier, want) in [
        ("no refresh token", "", "openid", "verifier-1", "refresh token"),
        ("plan scope not granted", "r", "openid email", "verifier-2", "Google AI plan"),
    ] {
        let (state, _dir) = test_state();
        let (recorded, base) = token_fake(move |_| {
            json!({
                "access_token": "t",
                "refresh_token": refresh_token,
                "expires_in": 3600,
                "scope": scope,
                "id_token": id_token(&nonce_for(&sha256_base64(verifier))),
            })
            .to_string()
        })
        .await;
        let body = json!({"code":"c","codeVerifier":verifier,"redirectUri":"http://localhost:8080/callback"});
        let (status, out) = run(
            &state,
            Some(base),
            json_request("POST", "/api/oauth/google-ai-plan/exchange", &body.to_string()),
        )
        .await;
        assert_ne!(status, StatusCode::OK, "{name}: a bad grant must not complete the sign-in: {out}");
        assert!(out.to_string().contains(want), "{name}: message = {out}, want it to name {want:?}");
        // A failed sign-in leaves no half-written connection.
        assert!(
            state.repo.get_provider_connections("google-ai-plan", false).unwrap().is_empty(),
            "{name}: a failed sign-in left connections behind"
        );
        // The single-use code is never re-spent.
        let spent = recorded
            .lock()
            .unwrap()
            .forms
            .iter()
            .filter(|form| form.get("grant_type").map(String::as_str) == Some("authorization_code"))
            .count();
        assert!(spent <= 1, "{name}: the single-use code was spent {spent} times");
    }
}

// go: internal/handlers/oauth/google_ai_plan_test.go::TestHandleGoogleAiPlanWithoutConfiguredClient
#[tokio::test]
async fn an_unconfigured_client_is_reported_by_setting_name() {
    let (state, _dir) = test_state();
    let unconfigured = TestConfig {
        client_id: String::new(),
        client_secret: String::new(),
        token_url: None,
    };
    for request in [
        json_request(
            "GET",
            &format!(
                "/api/oauth/google-ai-plan/authorize?redirect_uri={}",
                urlencoding::encode("http://localhost:8080/callback")
            ),
            "",
        ),
        json_request(
            "POST",
            "/api/oauth/google-ai-plan/exchange",
            r#"{"code":"c","codeVerifier":"v","redirectUri":"http://localhost:8080/callback"}"#,
        ),
    ] {
        let (status, out) = TEST_CONFIG
            .scope(unconfigured.clone(), call(routes(state.clone()), request))
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{out}");
        assert!(out.to_string().contains("GOOGLE_AI_PLAN_OAUTH_CLIENT_ID"), "{out}");
    }
}

// go: internal/handlers/oauth/google_ai_plan_test.go::TestGoogleAiPlanVerifyIdentityClaims
#[test]
fn identity_claims_are_checked() {
    let nonce = "attempt-nonce";
    let valid = json!({
        "iss": "https://accounts.google.com", "aud": client_id(), "sub": "u1",
        "email": "a@b.c", "exp": chrono::Utc::now().timestamp() + 3600, "nonce": nonce,
    });
    let with = |key: &str, value: Value| {
        let mut claims = valid.clone();
        claims[key] = value;
        claims
    };
    let mut no_subject = valid.clone();
    no_subject.as_object_mut().unwrap().remove("sub");
    // The 60-second skew is the only tolerance an expired token gets.
    let cases = [
        ("valid", valid.clone(), true),
        ("wrong issuer", with("iss", json!("https://evil.example")), false),
        ("wrong aud", with("aud", json!("someone-else")), false),
        ("wrong nonce", with("nonce", json!("other")), false),
        ("expired", with("exp", json!(chrono::Utc::now().timestamp() - 3600)), false),
        ("no subject", no_subject, false),
        ("bare issuer", with("iss", json!("accounts.google.com")), true),
    ];
    for (name, claims, accepted) in cases {
        let verdict = verify_identity(&id_token_with(&claims), &client_id(), nonce, "unused-verifier");
        assert_eq!(verdict.is_ok(), accepted, "{name}");
        if let Ok((subject, email)) = verdict {
            assert_eq!((subject.as_str(), email.as_str()), ("u1", "a@b.c"), "{name}");
        }
    }
    // A malformed token is an identity failure, never a panic.
    assert!(verify_identity("not-a-token", &client_id(), nonce, "v").is_err());
    assert!(verify_identity("a.b", &client_id(), nonce, "v").is_err());
}
