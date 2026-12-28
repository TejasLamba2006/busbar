//! Go `handlers/oauth/cline_test.go` and `cline_seal_test.go`.

use super::cline::{ClineEndpoints, authorize, decode_cline_code, exchange};
use crate::test_support::{serve, test_state};
use axum::{
    Router,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn host(name: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("host", name.parse().unwrap());
    headers
}

async fn text(response: Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn token_endpoint(
    reply: impl Fn(usize) -> Value + Clone + Send + Sync + 'static,
) -> ClineEndpoints {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route(
        "/api/v1/auth/token",
        axum::routing::post(move || {
            let (calls, reply) = (Arc::clone(&calls), reply.clone());
            async move { axum::Json(reply(calls.fetch_add(1, Ordering::SeqCst) + 1)) }
        }),
    );
    ClineEndpoints {
        token_url: format!("{}/api/v1/auth/token", serve(router).await),
        ..ClineEndpoints::default()
    }
}

// go: internal/handlers/oauth/cline_test.go::TestHandleClineAuthorize
#[tokio::test]
async fn authorize_returns_the_cline_login() {
    let response = authorize(
        &query(&[("provider", "clinepass")]),
        &host("example.com"),
        &ClineEndpoints::default(),
    );
    let (status, body) = text(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for want in [
        r#""authUrl":"https://api.cline.bot/api/v1/auth/authorize?"#,
        "client_type=extension",
        "example.com%2Fcallback",
        r#""state":"#,
        r#""codeVerifier":"#,
        r#""codeChallenge":"#,
        r#""flowType":"authorization_code""#,
        r#""provider":"clinepass""#,
    ] {
        assert!(
            body.contains(want),
            "authorize response missing {want:?}: {body}"
        );
    }
}

// go: internal/handlers/oauth/cline_test.go::TestHandleClineAuthorize_redirectURIOverride
#[tokio::test]
async fn an_explicit_redirect_uri_is_honoured() {
    let q = query(&[
        ("provider", "cline"),
        ("redirect_uri", "http://localhost:9999/cb"),
    ]);
    let (status, body) = text(authorize(&q, &HeaderMap::new(), &ClineEndpoints::default())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains("localhost%3A9999%2Fcb"),
        "explicit redirect_uri override not honored: {body}"
    );
}

// go: internal/handlers/oauth/cline_test.go::TestHandleClineAuthorize_redirectURISchemeRejected
#[tokio::test]
async fn a_non_http_redirect_uri_is_ignored() {
    let q = query(&[
        ("provider", "cline"),
        ("redirect_uri", "javascript:alert(1)"),
    ]);
    let (status, body) = text(authorize(&q, &HeaderMap::new(), &ClineEndpoints::default())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body.contains("javascript"),
        "non-http redirect_uri must be ignored: {body}"
    );
}

// go: internal/handlers/oauth/cline_test.go::TestHandleClineAuthorize_badProvider
#[tokio::test]
async fn authorize_rejects_an_unknown_provider() {
    let (status, _) = text(authorize(
        &query(&[("provider", "google")]),
        &HeaderMap::new(),
        &ClineEndpoints::default(),
    ))
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/oauth/cline_test.go::TestHandleClineExchange_missing
#[tokio::test]
async fn exchange_needs_a_code() {
    let (state, _dir) = test_state();
    let (status, body) = text(
        exchange(
            &state,
            br#"{"provider":"cline"}"#,
            &HeaderMap::new(),
            &ClineEndpoints::default(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// go: internal/handlers/oauth/cline_test.go::TestHandleClineExchange_success
#[tokio::test]
async fn exchange_swaps_the_code_for_tokens() {
    let endpoints = token_endpoint(|_| json!({"success": true, "data": {"accessToken": "acc-123", "refreshToken": "ref-456", "expiresIn": 3600}})).await;
    let (state, _dir) = test_state();
    let body = br#"{"provider":"clinepass","code":"c","codeVerifier":"v","redirectUri":"http://localhost:8080/callback"}"#;
    let (status, reply) = text(exchange(&state, body, &HeaderMap::new(), &endpoints).await).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    for want in [
        r#""status":"authorized""#,
        r#""provider":"clinepass""#,
        r#""connectionId":"#,
    ] {
        assert!(
            reply.contains(want),
            "exchange response missing {want:?}: {reply}"
        );
    }
}

// go: internal/handlers/oauth/cline_test.go::TestHandleClineExchange_base64Code
#[tokio::test]
async fn a_pasted_token_bundle_needs_no_exchange() {
    let bundle =
        STANDARD.encode(r#"{"accessToken":"b64-acc","refreshToken":"b64-ref","email":"u@x.io"}"#);
    let (state, _dir) = test_state();
    let body = json!({"provider": "cline", "code": bundle}).to_string();
    let (status, reply) = text(
        exchange(
            &state,
            body.as_bytes(),
            &HeaderMap::new(),
            &ClineEndpoints::default(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply.contains(r#""status":"authorized""#), "{reply}");
}

// go: internal/handlers/oauth/cline_test.go::TestHandleClineExchange_base64Code_NamesByEmail
#[tokio::test]
async fn a_bundle_names_the_connection_by_email() {
    let bundle = URL_SAFE
        .encode(r#"{"accessToken":"email-acc","refreshToken":"email-ref","email":"steam@example.com","firstName":"steam","lastName":"bang"}"#)
        .trim_end_matches('=')
        .to_owned();
    let (state, _dir) = test_state();
    let body = json!({"provider": "clinepass", "code": bundle}).to_string();
    let (status, reply) = text(
        exchange(
            &state,
            body.as_bytes(),
            &HeaderMap::new(),
            &ClineEndpoints::default(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(
        reply.contains(r#""name":"steam@example.com""#),
        "expected connection named by email, got {reply}"
    );
}

// go: internal/handlers/oauth/cline_test.go::TestDecodeClineCode_base64urlWithTrailingSegment
#[test]
fn a_bundle_with_a_trailing_segment_decodes() {
    let bundle = URL_SAFE
        .encode(r#"{"accessToken":"url-acc","refreshToken":"url-ref"}"#)
        .trim_end_matches('=')
        .to_owned()
        + "R71IQYtsIYJaRkUAVrWUN25dbMgk72h0UhqV6aR-6LQ=";
    assert_eq!(
        decode_cline_code(&bundle),
        Some(("url-acc".to_owned(), "url-ref".to_owned()))
    );
}

// go: internal/handlers/oauth/cline_seal_test.go::TestHandleClineExchange_SealsTokensAndPreservesRefreshOnRelogin
#[tokio::test]
async fn tokens_are_sealed_and_a_relogin_keeps_the_refresh_token() {
    let (access, refresh) = ("cline-at-secret", "cline-rt-secret");
    let endpoints = token_endpoint(move |call| {
        if call == 1 {
            json!({"success": true, "data": {"accessToken": access, "refreshToken": refresh, "expiresIn": 3600}})
        } else {
            json!({"success": true, "data": {"accessToken": access, "expiresIn": 3600}})
        }
    })
    .await;
    let (state, _dir) = test_state();
    let vault = busbar_auth::vault::Vault::new(b"01234567890123456789012345678901").expect("vault");
    state
        .repo
        .set_vault(Some(Arc::new(busbar_auth::vault::RepoVault(vault))));
    let login = |code: &str, name: &str| {
        json!({"provider": "clinepass", "code": code, "codeVerifier": "v", "redirectUri": "http://127.0.0.1:0/callback", "name": name}).to_string()
    };
    let (status, body) = text(
        exchange(
            &state,
            login("code-1", "Initial Cline").as_bytes(),
            &HeaderMap::new(),
            &endpoints,
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "first exchange: {body}");
    let id = format!("clinepass-{}", super::pkce_core::short_hash(access));
    let raw = |state: &busbar_api::ApiState| -> String {
        let id = id.clone();
        state
            .db
            .with(move |conn| {
                conn.query_row(
                    "SELECT data FROM providerConnections WHERE id = ?",
                    [&id],
                    |row| row.get(0),
                )
                .map_err(|error| busbar_db::Error::Internal(error.to_string()))
            })
            .unwrap()
    };
    let at_rest = raw(&state);
    assert!(
        !at_rest.contains(access) && !at_rest.contains(refresh),
        "tokens stored plaintext at rest after create: {at_rest}"
    );
    let created = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("row");
    assert!(
        created.data.contains(access) && created.data.contains(refresh),
        "reader did not hydrate tokens: {}",
        created.data
    );
    let (status, body) = text(
        exchange(
            &state,
            login("code-2", "Relogin Cline").as_bytes(),
            &HeaderMap::new(),
            &endpoints,
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "relogin exchange: {body}");
    let at_rest = raw(&state);
    assert!(
        !at_rest.contains(access) && !at_rest.contains(refresh),
        "tokens stored plaintext at rest after relogin: {at_rest}"
    );
    let again = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("row");
    assert!(
        again.data.contains(refresh),
        "relogin dropped the sealed refresh token: {}",
        again.data
    );
    assert_eq!(again.name.as_deref(), Some("Relogin Cline"));
}
