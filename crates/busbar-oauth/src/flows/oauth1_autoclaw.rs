use super::{authorize_with, captcha_config_at, exchange_with, profile_email_at, upstream_at};
use crate::test_support::{serve, test_state};
use axum::{Router, http::StatusCode, routing::post};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

// go: internal/handlers/oauth/autoclaw_test.go::TestAutoclawOAuthAuthorizeAndExchange
#[tokio::test]
async fn authorize_and_exchange() {
    let (state, _dir) = test_state();
    let response = exchange_with(&state, br#"{"code":""}"#, "http://127.0.0.1:1").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let loopback =
        crate::flows::autoclaw_loopback::test_server(0, std::time::Duration::from_secs(1));
    let query = std::collections::HashMap::from([("state".to_owned(), "requested".to_owned())]);
    let response = authorize_with(&state, &query, loopback.clone(), "http://127.0.0.1:1").await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(
        loopback.snapshot().1,
        0,
        "failed authorize releases its waiter"
    );
    let captured = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let authorize_seen = Arc::clone(&captured);
    let exchange_seen = Arc::clone(&captured);
    let upstream = serve(
        Router::new()
            .route("/userapi/overseasv1/zai-oauth-url", post(move |axum::extract::Json(body): axum::extract::Json<Value>| {
                authorize_seen.lock().unwrap().push(("authorize".into(), body));
                async { axum::Json(json!({"code":0,"data":{"oauth_url":"https://chat.z.ai/oauth/authorize?state=abc","state":"abc"}})) }
            }))
            .route("/userapi/overseasv1/zai-oauth-login", post(move |axum::extract::Json(body): axum::extract::Json<Value>| {
                exchange_seen.lock().unwrap().push(("exchange".into(), body));
                async { axum::Json(json!({"code":0,"data":{"user_id":"u-1","access_token":"at-1","refresh_token":"rt-1"}})) }
            }))
            .route("/userapi/v1/user-profile", post(|| async {
                axum::Json(json!({"code":0,"data":{"email":"user@example.com","user_id":"u-1"}}))
            })),
    ).await;
    let (state, _dir) = test_state();
    let auth_call = upstream_at(
        &state,
        &upstream,
        "/userapi/overseasv1/zai-oauth-url",
        &json!({"source_id":"autoclaw"}),
        "zh-CN",
    )
    .await
    .unwrap();
    assert_eq!(
        auth_call.pointer("/data/state").and_then(Value::as_str),
        Some("abc")
    );
    let login_call = upstream_at(
        &state,
        &upstream,
        "/userapi/overseasv1/zai-oauth-login",
        &json!({"code":"code-1","state":"abc"}),
        "zh-CN",
    )
    .await
    .unwrap();
    assert_eq!(
        login_call
            .pointer("/data/access_token")
            .and_then(Value::as_str),
        Some("at-1")
    );
    let email = profile_email_at(&state, &upstream, "device-1", "Bearer at-1").await;
    let exchange_response = exchange_with(
        &state,
        br#"{"code":"code-1","state":"abc","deviceId":"device-1"}"#,
        &upstream,
    )
    .await;
    assert_eq!(exchange_response.status(), StatusCode::OK);
    let saved = state
        .repo
        .get_provider_connections("autoclaw", false)
        .expect("connections");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].name.as_deref(), Some("user@example.com"));
    assert_eq!(email, "user@example.com");
    assert!(
        upstream_at(&state, &upstream, "/missing", &json!({}), "en")
            .await
            .is_err()
    );
    let seen = captured.lock().unwrap();
    assert_eq!(seen[0].1["source_id"], "autoclaw");
    assert_eq!(seen[1].1["code"], "code-1");
}

// go: internal/handlers/oauth/autoclaw_test.go::TestAutoclawCaptchaConfigProofAndRedirectURI
#[tokio::test]
async fn captcha_config_proof_and_redirect_uri() {
    let (state, _dir) = test_state();
    let app = Router::new().route("/userapi/overseasv1/oauth-captcha-config", post(|| async {
        axum::Json(json!({"code":0,"data":{"enabled":true,"region":"ga","prefix":"sq51tr","scene_id":"18vhnjxl"}}))
    }));
    let origin = serve(app).await;
    let response = captcha_config_at(&state, &origin).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("18vhnjxl"));
    let app = Router::new().route("/userapi/overseasv1/oauth-captcha-config", post(|| async {
        axum::Json(json!({"code":0,"data":{"enabled":true,"region":"ga","prefix":"sq51tr","scene_id":"18vhnjxl"}}))
    })).route("/userapi/overseasv1/zai-oauth-url", post(|axum::extract::Json(body): axum::extract::Json<Value>| async move {
        assert_eq!(body["ali_captcha_verify_param"], "proof-123");
        assert_eq!(body["navigate_uri"], "http://localhost:18432/auth/callback-zai");
        axum::Json(json!({"code":0,"data":{"oauth_url":"https://chat.z.ai/oauth/authorize?state=abc","state":"abc"}}))
    }));
    let origin = serve(app).await;
    let config = upstream_at(
        &state,
        &origin,
        "/userapi/overseasv1/oauth-captcha-config",
        &json!({}),
        "en",
    )
    .await
    .unwrap();
    assert_eq!(
        config.pointer("/data/scene_id").and_then(Value::as_str),
        Some("18vhnjxl")
    );
    let loopback =
        crate::flows::autoclaw_loopback::test_server(0, std::time::Duration::from_secs(1));
    let query =
        std::collections::HashMap::from([("captcha_proof".to_owned(), "proof-123".to_owned())]);
    let authorize = authorize_with(&state, &query, loopback.clone(), &origin).await;
    assert_eq!(authorize.status(), StatusCode::OK);
    let body = axum::body::to_bytes(authorize.into_body(), 1 << 20)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("chat.z.ai/oauth/authorize"));
    assert_eq!(loopback.snapshot().1, 1);
    loopback.stop();
}

// go: internal/handlers/oauth/autoclaw_test.go::TestAutoclawUserEmail
#[tokio::test]
async fn user_email_fetches_profile() {
    let app = Router::new().route(
        "/userapi/v1/user-profile",
        post(
            |headers: axum::http::HeaderMap,
             axum::extract::Json(body): axum::extract::Json<Value>| async move {
                assert_eq!(
                    headers.get("authorization").and_then(|v| v.to_str().ok()),
                    Some("Bearer at-1")
                );
                assert_eq!(body, json!({"source_id":"autoclaw","device_id":"device-1"}));
                axum::Json(json!({"code":0,"data":{"email":" user@example.com "}}))
            },
        ),
    );
    let origin = serve(app).await;
    let (state, _dir) = test_state();
    assert_eq!(
        profile_email_at(&state, &origin, "device-1", "Bearer at-1").await,
        "user@example.com"
    );
}
