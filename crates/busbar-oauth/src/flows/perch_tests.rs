//! Perch sign-in and refresh against a loopback stand-in for app.perchai.app / its GoTrue proxy;
//! the expected calls are those of Busbar's `tests/unit/perch-provider.test.js` and `refreshPerchToken`.
use crate::{
    OauthRefresher,
    endpoint::TEST_ENDPOINTS,
    test_support::{call, json_request, serve, test_state},
};
use axum::{
    Json, Router,
    extract::Query,
    http::{HeaderMap, StatusCode},
    routing::{post, put},
};
use busbar_auth::token_refresh::TokenRefresher;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

type Log = Arc<Mutex<Vec<(String, Value)>>>;

/// The Perch app: auth config, the proxied GoTrue token and user calls.
async fn perch_app(token_status: StatusCode, token_reply: Value) -> (String, Log) {
    let log: Log = Arc::default();
    let (config_log, token_log, user_log) = (log.clone(), log.clone(), log.clone());
    let base = Arc::new(Mutex::new(String::new()));
    let config_base = base.clone();
    let router = Router::new()
        .route(
            "/api/perch-terminal/cli-auth/config",
            axum::routing::get(move || {
                let app = config_base.lock().unwrap().clone();
                async move {
                    let _ = &config_log;
                    Json(json!({"ok": true, "appUrl": app, "supabaseUrl": "https://proj.supabase.co", "supabaseAnonKey": "sb_publishable_test", "providers": ["google"]}))
                }
            }),
        )
        .route(
            "/data-edge/auth/v1/token",
            post(move |Query(query): Query<HashMap<String, String>>, headers: HeaderMap, Json(body): Json<Value>| async move {
                token_log.lock().unwrap().push((
                    "token".into(),
                    json!({"grant_type": query.get("grant_type"), "apikey": headers["apikey"].to_str().unwrap(), "body": body}),
                ));
                (token_status, Json(token_reply))
            }),
        )
        .route(
            "/data-edge/auth/v1/user",
            put(move |headers: HeaderMap, Json(body): Json<Value>| async move {
                user_log.lock().unwrap().push((
                    "user".into(),
                    json!({"authorization": headers["authorization"].to_str().unwrap(), "apikey": headers["apikey"].to_str().unwrap(), "body": body}),
                ));
                Json(json!({}))
            }),
        );
    let url = serve(router).await;
    *base.lock().unwrap() = url.clone();
    (url, log)
}

fn tokens() -> Value {
    json!({"access_token": "AT", "refresh_token": "RT", "expires_in": 3600, "user": {"id": "u1", "email": "a@b.c", "user_metadata": {"full_name": "Ada"}}})
}

#[tokio::test]
async fn authorize_builds_the_supabase_url_with_a_pkce_challenge() {
    let (base, _) = perch_app(StatusCode::OK, tokens()).await;
    let (state, _dir) = test_state();
    let router = super::perch::routes(state);
    let request = json_request("GET", "/api/oauth/perch/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A53123%2Fcallback", "");
    let (status, body) = TEST_ENDPOINTS
        .scope(vec![("https://app.perchai.app", base)], call(router, request))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = url::Url::parse(body["authUrl"].as_str().unwrap()).unwrap();
    assert_eq!((url.host_str(), url.path()), (Some("proj.supabase.co"), "/auth/v1/authorize"));
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(query["provider"], "google");
    assert_eq!(query["redirect_to"], "http://127.0.0.1:53123/callback");
    assert_eq!(query["code_challenge_method"], "s256");
    assert_eq!(query["prompt"], "select_account");
    assert_eq!(query["code_challenge"], super::pkce_core::sha256_base64(body["codeVerifier"].as_str().unwrap()));
    assert_eq!(body["flowType"], "authorization_code_pkce");
}

#[tokio::test]
async fn exchange_goes_through_the_data_edge_proxy_and_stores_the_session() {
    let (base, log) = perch_app(StatusCode::OK, tokens()).await;
    let (state, _dir) = test_state();
    let router = super::perch::routes(state.clone());
    let request = json_request(
        "POST",
        "/api/oauth/perch/exchange",
        &json!({"code": "http://127.0.0.1:53123/callback?code=abcdefabcdefabcdefabcdef", "codeVerifier": "VER"}).to_string(),
    );
    let (status, body) = TEST_ENDPOINTS.scope(vec![("https://app.perchai.app", base.clone())], call(router, request)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let log = log.lock().unwrap();
    let token = &log.iter().find(|(kind, _)| kind == "token").unwrap().1;
    assert_eq!(token["grant_type"], "pkce");
    assert_eq!(token["apikey"], "sb_publishable_test");
    assert_eq!(token["body"], json!({"auth_code": "abcdefabcdefabcdefabcdef", "code_verifier": "VER"}));
    // Perch lets an account use hosted models only when its signup source is the CLI.
    let user = &log.iter().find(|(kind, _)| kind == "user").expect("signup_source set").1;
    assert_eq!(user["authorization"], "Bearer AT");
    assert_eq!(user["body"], json!({"data": {"signup_source": "cli"}}));

    let id = body["id"].as_str().unwrap();
    let stored: Value = serde_json::from_str(&state.repo.get_provider_connection_by_id(id).unwrap().expect("saved").data).unwrap();
    assert_eq!((stored["accessToken"].as_str(), stored["refreshToken"].as_str(), stored["email"].as_str()), (Some("AT"), Some("RT"), Some("a@b.c")));
    assert_eq!(stored["providerSpecificData"], json!({"userId": "u1", "supabaseUrl": format!("{base}/data-edge"), "anonKey": "sb_publishable_test"}));
}

#[tokio::test]
async fn exchange_reports_the_vendor_error_and_a_failed_callback() {
    let (base, _) = perch_app(StatusCode::BAD_REQUEST, json!({"error_description": "code expired"})).await;
    let (state, _dir) = test_state();
    for (code, expected) in [
        ("abcdefabcdefabcdefabcdef", "Perch token exchange failed: code expired"),
        ("http://127.0.0.1:53123/callback?error=access_denied&error_description=user+said+no", "Perch sign-in failed: user said no"),
    ] {
        let request = json_request("POST", "/api/oauth/perch/exchange", &json!({"code": code, "codeVerifier": "VER"}).to_string());
        let (status, body) = TEST_ENDPOINTS
            .scope(vec![("https://app.perchai.app", base.clone())], call(super::perch::routes(state.clone()), request))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], expected);
    }
}

/// Refreshes are shared per refresh token, so each test spends its own.
fn connection(base: &str, refresh_token: &str) -> Map<String, Value> {
    Map::from_iter([
        ("refreshToken".into(), json!(refresh_token)),
        ("providerSpecificData".into(), json!({"supabaseUrl": format!("{base}/data-edge"), "anonKey": "sb_publishable_test"})),
    ])
}

#[tokio::test]
async fn refresh_rotates_the_token_through_the_proxy() {
    let (base, log) = perch_app(StatusCode::OK, json!({"access_token": "AT2", "refresh_token": "RT2", "expires_in": 3600})).await;
    let refreshed = OauthRefresher::new(reqwest::Client::new()).refresh("perch", &connection(&base, "RT-old")).await.unwrap();
    assert_eq!((refreshed.access_token.as_str(), refreshed.refresh_token.as_deref()), ("AT2", Some("RT2")));
    assert!(refreshed.expires_at.is_some());
    let log = log.lock().unwrap();
    assert_eq!(log[0].1, json!({"grant_type": "refresh_token", "apikey": "sb_publishable_test", "body": {"refresh_token": "RT-old"}}));
}

#[tokio::test]
async fn a_spent_refresh_token_is_an_error_not_a_retry() {
    let (base, _) = perch_app(StatusCode::BAD_REQUEST, json!({"error_code": "refresh_token_not_found"})).await;
    let error = OauthRefresher::new(reqwest::Client::new()).refresh("perch", &connection(&base, "RT-spent")).await.unwrap_err();
    assert!(matches!(error, busbar_core::Error::Upstream { status: 400, .. }), "{error:?}");
}
