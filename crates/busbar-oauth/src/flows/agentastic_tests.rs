//! Agentastic sign-in and refresh against loopback stand-ins.

use super::pkce_core::{self, PkceConfig};
use crate::{
    OauthRefresher,
    test_support::{serve, test_state},
};
use axum::{
    Router,
    http::{HeaderMap, StatusCode, Uri},
};
use busbar_auth::token_refresh::TokenRefresher;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

/// Records `(path?query, apikey header, body)` and answers with `reply`.
async fn upstream(status: u16, reply: &'static str) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let base = serve(Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: String| {
        let log = log.clone();
        async move {
            let apikey = headers.get("apikey").and_then(|v| v.to_str().ok()).unwrap_or_default();
            log.lock().unwrap().push((uri.to_string(), apikey.to_owned(), body));
            (StatusCode::from_u16(status).unwrap(), [("content-type", "application/json")], reply)
        }
    }))
    .await;
    (base, seen)
}

async fn body_json(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn sign_in_uses_a_loopback_callback_and_stores_the_exchanged_tokens() {
    let (state, _dir) = test_state();
    let query = HashMap::from([
        ("provider".to_owned(), "agentastic".to_owned()),
        ("redirect_uri".to_owned(), "http://localhost:20128/callback".to_owned()),
    ]);
    let start = body_json(
        pkce_core::authorize(&state, &pkce_core::pkce_lookup, &query, &HeaderMap::new()).await,
    )
    .await;
    let url = url::Url::parse(start["authUrl"].as_str().unwrap()).unwrap();
    assert!(url.as_str().starts_with("https://agentastic.com/signup?"));
    let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
    let state_id = start["state"].as_str().unwrap();
    assert_eq!(params["agent_callback"], format!("http://127.0.0.1:20128/callback?state={state_id}"));
    assert_eq!(params["agent_flow"], "3");
    let verifier = start["codeVerifier"].as_str().unwrap();
    assert_eq!(verifier.len(), 86, "64 random bytes");
    assert_eq!(params["agent_challenge"], pkce_core::sha256_base64(verifier));

    let (base, seen) = upstream(
        200,
        r#"{"access_token":"at-1","refresh_token":"rt-1","expires_in":57600,"user":{"id":"u1","email":"a@example.com"},"profile":{"tier":"free"}}"#,
    )
    .await;
    let lookup = move |provider: &str| {
        pkce_core::pkce_lookup(provider).map(|mut cfg: PkceConfig| {
            cfg.token_url = format!("{base}/v1/auth/provider/exchange");
            cfg
        })
    };
    let request = json!({
        "provider": "agentastic",
        // The CLI's pasted no-browser code.
        "code": format!("agentastic:{state_id}:auth-code-1"),
        "codeVerifier": verifier,
    });
    let done = body_json(
        pkce_core::exchange(&state, &lookup, request.to_string().as_bytes(), &HeaderMap::new(), busbar_auth::client_routes::Principal::Master).await,
    )
    .await;
    let id = done["connectionId"].as_str().unwrap_or_else(|| panic!("{done}")).to_owned();
    assert!(id.starts_with("ast-"));
    let (path, _, body) = seen.lock().unwrap()[0].clone();
    assert_eq!(path, "/v1/auth/provider/exchange");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"auth_code": "auth-code-1", "code_verifier": verifier})
    );
    let row = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
    assert_eq!((row.provider.as_str(), row.auth_type.as_str()), ("agentastic", "oauth"));
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["accessToken"], "at-1");
    assert_eq!(data["refreshToken"], "rt-1");
    assert_eq!(data["email"], "a@example.com");
    assert_eq!(data["providerSpecificData"], json!({"authMethod":"oauth","tier":"free","plan":"free","userId":"u1"}));
    assert!(data["expiresAt"].is_string() && data["lastRefreshAt"].is_string());
}

#[tokio::test]
async fn sign_in_uses_base64url_pkce_state_in_the_callback() {
    let (state, _dir) = test_state();
    const CALLBACK_PORT: u16 = 20130;
    let query = HashMap::from([
        ("provider".to_owned(), "agentastic".to_owned()),
        (
            "redirect_uri".to_owned(),
            format!("http://localhost:{CALLBACK_PORT}/callback"),
        ),
    ]);
    let start = body_json(
        pkce_core::authorize(&state, &pkce_core::pkce_lookup, &query, &HeaderMap::new()).await,
    )
    .await;
    let url = url::Url::parse(start["authUrl"].as_str().unwrap()).unwrap();
    assert_eq!(url.host_str(), Some("agentastic.com"));
    assert_eq!(url.path(), "/signup");
    let state_id = start["state"].as_str().unwrap();
    assert!(
        state_id.len() == 43
            && state_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "state must match the Go PKCE base64url state format"
    );
    let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        params["agent_callback"],
        format!("http://127.0.0.1:{CALLBACK_PORT}/callback?state={state_id}")
    );
}

#[tokio::test]
async fn refresh_rotates_the_token_and_a_spent_grant_is_dead() {
    let connection = Map::from_iter([("refreshToken".to_owned(), json!("rt-old"))]);
    let (base, seen) = upstream(200, r#"{"access_token":"at-2","refresh_token":"rt-2","expires_in":3600}"#).await;
    let refresher = OauthRefresher::new(reqwest::Client::new())
        .with_endpoint("agentastic", format!("{base}/auth/v1/token?grant_type=refresh_token"));
    let token = refresher.refresh("agentastic", &connection).await.unwrap();
    assert_eq!((token.access_token.as_str(), token.refresh_token.as_deref()), ("at-2", Some("rt-2")));
    let (path, apikey, body) = seen.lock().unwrap()[0].clone();
    assert_eq!(path, "/auth/v1/token?grant_type=refresh_token");
    assert_eq!(apikey, busbar_providers::agentastic::SUPABASE_ANON_KEY);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({"refresh_token": "rt-old"}));

    let (base, _) = upstream(400, r#"{"error_code":"refresh_token_already_used","msg":"Invalid Refresh Token"}"#).await;
    let refresher = OauthRefresher::new(reqwest::Client::new()).with_endpoint("agentastic", base);
    let spent = Map::from_iter([("refreshToken".to_owned(), json!("rt-spent"))]);
    let error = refresher.refresh("agentastic", &spent).await.unwrap_err();
    assert_eq!(busbar_chat::service::dead_grant_status(&error), Some(401), "{error}");
}
