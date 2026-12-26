use super::{trae_authorize, trae_exchange};
use crate::test_support::test_state;
#[cfg(test)]
use axum::{
    body::Body,
    extract::{Query, State},
    http::{Request, StatusCode},
};
use std::collections::HashMap;
use tower::ServiceExt;

async fn body(response: axum::response::Response) -> String {
    String::from_utf8_lossy(
        &axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap(),
    )
    .into_owned()
}

// go: internal/handlers/oauth/custom_test.go::TestHandleTraeExchange_pasteToken
#[tokio::test]
async fn trae_exchange_accepts_pasted_token() {
    let (state, _dir) = test_state();
    let response = trae_exchange(State(state), axum::body::Bytes::from_static(br#"{"code":"some-cloudide-jwt-token-value"}"#)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body(response).await.contains(r#""provider":"trae""#));
}

// go: internal/handlers/oauth/custom_test.go::TestHandleTraeAuthorize_shape
#[tokio::test]
async fn trae_authorize_returns_success_or_gateway_error() {
    let (state, _dir) = test_state();
    let response = trae_authorize(State(state), Query(HashMap::new())).await;
    assert!(matches!(
        response.status(),
        StatusCode::OK | StatusCode::BAD_GATEWAY
    ));
}

// go: internal/handlers/oauth/custom_test.go::TestHandleWindsurfAuthorize_shape
#[tokio::test]
async fn windsurf_authorize_returns_expected_shape() {
    let app = crate::flows::dashboard_routes(crate::test_support::test_state().0);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/oauth/windsurf/authorize")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result = body(response).await;
    for expected in [
        "windsurf.com/windsurf/signin",
        "response_type",
        "3GUryQ7ldAeKEuD2obYnppsnmj58eP5u",
    ] {
        assert!(result.contains(expected), "missing {expected}: {result}");
    }
}
