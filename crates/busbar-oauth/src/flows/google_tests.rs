//! Go `handlers/oauth/antigravity_test.go` and `agy_acp_test.go`.

use super::google::{
    AGY_ACP, ANTIGRAVITY, GoogleEndpoints, antigravity_redirect_uri, authorize, exchange,
};
use crate::test_support::{serve, test_state};
use axum::{
    Router,
    body::Body,
    extract::Form,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::collections::HashMap;
use tower::ServiceExt;

const REDIRECT: &str = "http://localhost:20130/callback";

fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

async fn json_of(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn url_param(url: &str, key: &str) -> String {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

/// A token endpoint that insists on the code and redirect, answering with `id_token` claims.
async fn token_server(
    code: &'static str,
    id_token: &'static str,
    access: &'static str,
    refresh: &'static str,
) -> GoogleEndpoints {
    let router = Router::new().route(
        "/token",
        axum::routing::post(
            move |Form(form): Form<HashMap<String, String>>| async move {
                if form.get("redirect_uri").map(String::as_str) != Some(REDIRECT) {
                    return (StatusCode::BAD_REQUEST, "redirect mismatch").into_response();
                }
                if form.get("code").map(String::as_str) != Some(code) {
                    return (StatusCode::BAD_REQUEST, r#"{"error":"invalid_grant"}"#)
                        .into_response();
                }
                axum::Json(json!({
                    "access_token": access, "refresh_token": refresh, "expires_in": 3600,
                    "token_type": "Bearer", "id_token": id_token,
                    "scope": "https://www.googleapis.com/auth/cloud-platform",
                }))
                .into_response()
            },
        ),
    );
    GoogleEndpoints {
        token_url: format!("{}/token", serve(router).await),
        ..GoogleEndpoints::default()
    }
}

// go: internal/handlers/oauth/antigravity_test.go::TestHandleAntigravityAuthorize
#[tokio::test]
async fn authorize_builds_the_google_url() {
    let q = query(&[("state", "custom_state_123"), ("redirect_uri", REDIRECT)]);
    let (status, body) = json_of(authorize(&q, 20130, &GoogleEndpoints::default())).await;
    assert_eq!(status, StatusCode::OK);
    let url = body["url"].as_str().unwrap();
    assert_eq!(
        url::Url::parse(url).unwrap().host_str(),
        Some("accounts.google.com")
    );
    assert_eq!(url_param(url, "redirect_uri"), REDIRECT);
    assert_eq!(body["redirectUri"], REDIRECT);
    assert_eq!(url_param(url, "state"), "custom_state_123");
    assert_eq!(url_param(url, "access_type"), "offline");
    assert_eq!(
        url_param(url, "scope"),
        "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile https://www.googleapis.com/auth/cclog https://www.googleapis.com/auth/experimentsandconfigs"
    );
    let redirect = authorize(
        &query(&[("redirect", "true")]),
        20130,
        &GoogleEndpoints::default(),
    );
    assert_eq!(redirect.status(), StatusCode::FOUND);
    assert!(
        redirect.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .starts_with("https://accounts.google.com/")
    );
}

// go: internal/handlers/oauth/antigravity_test.go::TestGetAntigravityRedirectURI
#[test]
fn the_redirect_uri_rules() {
    assert_eq!(
        antigravity_redirect_uri(&query(&[("redirect_uri", REDIRECT)]), 20130),
        REDIRECT,
        "explicit loopback callback wins"
    );
    assert_eq!(
        antigravity_redirect_uri(
            &query(&[
                ("proxy", "1"),
                ("redirect_uri", "http://localhost:80/callback")
            ]),
            20130
        ),
        REDIRECT,
        "reverse proxy pins the callback to the gateway listener"
    );
    assert_eq!(
        antigravity_redirect_uri(&query(&[]), 20130),
        "http://localhost:8080/callback",
        "invalid callback falls back"
    );
}

// go: internal/handlers/oauth/antigravity_test.go::TestHandleAntigravityAuthorizeProxyRedirect
#[tokio::test]
async fn a_proxied_authorize_uses_the_gateway_callback() {
    let q = query(&[
        ("proxy", "1"),
        ("redirect_uri", "http://localhost:80/callback"),
        ("state", "proxy-state"),
    ]);
    let (status, body) = json_of(authorize(&q, 20130, &GoogleEndpoints::default())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["redirectUri"], REDIRECT);
    assert_eq!(
        url_param(body["authUrl"].as_str().unwrap(), "redirect_uri"),
        REDIRECT
    );
}

// go: internal/handlers/oauth/antigravity_test.go::TestHandleAntigravityExchangeErrors
#[tokio::test]
async fn exchange_errors() {
    let (state, _dir) = test_state();
    let router = super::dashboard_routes(state.clone());
    let get = router
        .clone()
        .oneshot(
            Request::get("/api/oauth/antigravity/exchange")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        get.status(),
        StatusCode::METHOD_NOT_ALLOWED,
        "method must be post"
    );
    for (name, body) in [
        (
            "missing code",
            r#"{"redirectUri":"http://localhost:20130/callback"}"#,
        ),
        ("missing redirect uri", r#"{"code":"code-123"}"#),
        (
            "invalid redirect uri",
            r#"{"code":"code-123","redirectUri":"javascript:alert(1)"}"#,
        ),
    ] {
        let (status, _) = json_of(
            exchange(
                &state,
                ANTIGRAVITY,
                body.as_bytes(),
                &GoogleEndpoints::default(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
    }
}

// go: internal/handlers/oauth/antigravity_test.go::TestHandleAntigravityExchangeSuccess
#[tokio::test]
async fn a_successful_exchange_stores_the_connection_and_keeps_a_custom_project() {
    let endpoints = token_server(
        "valid_google_code_123",
        "eyJhbGciOiJub25lIn0.eyJlbWFpbCI6ImFudGlncmF2aXR5LXVzZXJAZ21haWwuY29tIn0.",
        "ya29.mock_access_token_xyz",
        "1//mock_refresh_token_uvw",
    )
    .await;
    let (state, _dir) = test_state();
    let body = format!(
        r#"{{"code":"valid_google_code_123","redirectUri":"{REDIRECT}","state":"state-123"}}"#
    );
    let (status, response) =
        json_of(exchange(&state, ANTIGRAVITY, body.as_bytes(), &endpoints).await).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["success"], true);
    assert_eq!(response["connection"]["provider"], "antigravity");
    assert_eq!(
        response["connection"]["email"],
        "antigravity-user@gmail.com"
    );
    let id = response["connection"]["id"]
        .as_str()
        .expect("connection id")
        .to_owned();
    let row = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("row");
    assert_eq!(
        (row.provider.as_str(), row.auth_type.as_str(), row.is_active),
        ("antigravity", "oauth", 1)
    );
    assert!(
        row.name
            .as_deref()
            .unwrap_or_default()
            .contains("antigravity-user@gmail.com")
    );
    let mut data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["accessToken"], "ya29.mock_access_token_xyz");
    assert_eq!(data["refreshToken"], "1//mock_refresh_token_uvw");
    assert_eq!(data["email"], "antigravity-user@gmail.com");
    assert_eq!(data["projectId"], "aicode-consumers");
    data["projectId"] = json!("my-custom-project");
    state
        .repo
        .replace_provider_connection_payload(
            &id,
            row.name.as_deref().unwrap_or_default(),
            &data.to_string(),
        )
        .unwrap();
    let (status, _) =
        json_of(exchange(&state, ANTIGRAVITY, body.as_bytes(), &endpoints).await).await;
    assert_eq!(status, StatusCode::OK, "second exchange");
    let again = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("row");
    assert_eq!(
        serde_json::from_str::<Value>(&again.data).unwrap()["projectId"],
        "my-custom-project"
    );
}

// go: internal/handlers/oauth/agy_acp_test.go::TestHandleAGYACPAuthorize
#[tokio::test]
async fn agy_acp_authorize_builds_the_google_url() {
    let q = query(&[("state", "acp_state_1"), ("redirect_uri", REDIRECT)]);
    let (status, body) = json_of(authorize(&q, 20130, &GoogleEndpoints::default())).await;
    assert_eq!(status, StatusCode::OK);
    let url = body["url"].as_str().unwrap();
    assert_eq!(
        url::Url::parse(url).unwrap().host_str(),
        Some("accounts.google.com")
    );
    assert_eq!(url_param(url, "redirect_uri"), REDIRECT);
    assert_eq!(body["state"], "acp_state_1");
    assert_eq!(url_param(url, "access_type"), "offline");
}

// go: internal/handlers/oauth/agy_acp_test.go::TestHandleAGYACPExchangeStoresOwnConnection
#[tokio::test]
async fn agy_acp_stores_its_own_connection() {
    let endpoints = token_server(
        "acp_code_123",
        "eyJhbGciOiJub25lIn0.eyJlbWFpbCI6ImFjcC11c2VyQGdtYWlsLmNvbSJ9.",
        "ya29.acp_access",
        "1//acp_refresh",
    )
    .await;
    let (state, _dir) = test_state();
    let body = format!(r#"{{"code":"acp_code_123","redirectUri":"{REDIRECT}"}}"#);
    let (status, response) =
        json_of(exchange(&state, AGY_ACP, body.as_bytes(), &endpoints).await).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        (
            response["success"].as_bool(),
            response["connection"]["provider"].as_str()
        ),
        (Some(true), Some("agy-acp"))
    );
    assert_eq!(response["connection"]["email"], "acp-user@gmail.com");
    let id = response["connection"]["id"].as_str().unwrap().to_owned();
    assert!(
        id.starts_with("agcpy-"),
        "connection id = {id}, want agcpy- prefix"
    );
    let row = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("row");
    assert_eq!(
        (row.provider.as_str(), row.auth_type.as_str()),
        ("agy-acp", "oauth")
    );
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(
        (data["accessToken"].as_str(), data["refreshToken"].as_str()),
        (Some("ya29.acp_access"), Some("1//acp_refresh"))
    );
    assert!(
        data["expiresAt"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "missing expiresAt: {data}"
    );
    assert!(
        state
            .repo
            .get_provider_connections("antigravity", false)
            .unwrap()
            .is_empty(),
        "agy-acp login wrote antigravity rows"
    );
    let (status, _) = json_of(exchange(&state, AGY_ACP, body.as_bytes(), &endpoints).await).await;
    assert_eq!(status, StatusCode::OK, "second exchange");
    assert_eq!(
        state
            .repo
            .get_provider_connections("agy-acp", false)
            .unwrap()
            .len(),
        1,
        "re-login created extra rows"
    );
}

// go: internal/handlers/oauth/agy_acp_test.go::TestHandleAGYACPExchangeErrors
#[tokio::test]
async fn agy_acp_exchange_errors() {
    let (state, _dir) = test_state();
    for (name, body) in [
        (
            "missing code",
            r#"{"redirectUri":"http://localhost:20130/callback"}"#,
        ),
        ("missing redirect", r#"{"code":"abc"}"#),
        (
            "invalid redirect",
            r#"{"code":"abc","redirectUri":"not-a-url"}"#,
        ),
    ] {
        let (status, _) = json_of(
            exchange(
                &state,
                AGY_ACP,
                body.as_bytes(),
                &GoogleEndpoints::default(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
    }
}
