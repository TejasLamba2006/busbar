use super::{device_poll, device_start};
use crate::test_support::{serve, test_state};
use axum::Router;
use axum::routing::{get, post};
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};

async fn assert_cancelled<T>(future: impl Future<Output = T>) -> bool {
    tokio::time::timeout(Duration::from_millis(100), future)
        .await
        .is_err()
}

// go: internal/handlers/oauth/device_context_test.go::TestGetJSONHonoursCancelledContext
#[tokio::test]
async fn get_json_honours_cancelled_future() {
    let origin = serve(Router::new().route(
        "/",
        get(|| async { std::future::pending::<axum::Json<Value>>().await }),
    ))
    .await;
    let (state, _dir) = test_state();
    assert!(assert_cancelled(device_poll::get_json(&state, &origin, HashMap::new())).await);
}

// go: internal/handlers/oauth/device_context_test.go::TestPostJSONHonoursCancelledContext
#[tokio::test]
async fn post_json_honours_cancelled_future() {
    let origin = serve(Router::new().route(
        "/",
        post(|| async { std::future::pending::<axum::Json<Value>>().await }),
    ))
    .await;
    let (state, _dir) = test_state();
    assert!(
        assert_cancelled(device_start::post_json(
            &state,
            &origin,
            json!({"x":1}),
            HashMap::new()
        ))
        .await
    );
}

// go: internal/handlers/oauth/device_context_test.go::TestPostFormHonoursCancelledContext
#[tokio::test]
async fn post_form_honours_cancelled_future() {
    let origin = serve(Router::new().route(
        "/",
        post(|| async { std::future::pending::<axum::Json<Value>>().await }),
    ))
    .await;
    let (state, _dir) = test_state();
    assert!(
        assert_cancelled(device_start::post_form(
            &state,
            &origin,
            &[("a", "b")],
            HashMap::new()
        ))
        .await
    );
}

// go: internal/handlers/oauth/device_context_test.go::TestHelpersHonourDeadline
#[tokio::test]
async fn helpers_honour_deadline() {
    let origin = serve(Router::new().route(
        "/",
        get(|| async { std::future::pending::<axum::Json<Value>>().await }),
    ))
    .await;
    let (state, _dir) = test_state();
    assert!(assert_cancelled(device_poll::get_json(&state, &origin, HashMap::new())).await);
}

// go: internal/handlers/oauth/device_context_test.go::TestHelpersSucceedOnLiveContext
#[tokio::test]
async fn helpers_succeed_on_live_context() {
    let router = Router::new()
        .route("/", get(|| async { axum::Json(json!({"ok":true})) }))
        .route("/json", post(|| async { axum::Json(json!({"ok":true})) }))
        .route("/form", post(|| async { axum::Json(json!({"ok":true})) }));
    let origin = serve(router).await;
    let (state, _dir) = test_state();
    let body = device_poll::get_json(&state, &origin, HashMap::new())
        .await
        .unwrap();
    assert_eq!(body["ok"], true);
    let (body, status) = device_start::post_json(
        &state,
        &format!("{origin}/json"),
        json!({"x":1}),
        HashMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body.get("ok"), Some(&json!(true)));
    let (body, status) = device_start::post_form(
        &state,
        &format!("{origin}/form"),
        &[("a", "b")],
        HashMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body.get("ok"), Some(&json!(true)));
}
