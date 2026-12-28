use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Method, StatusCode, header},
    routing::get,
};
use busbar_tokensaver::headroom_detect::DEFAULT_URL;

use super::{build_client, forward, proxy, settings};
use crate::media::test_support::{serve, state};

async fn json_upstream() -> String {
    let address = serve(Router::new().route(
        "/health",
        get(|| async {
            (
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"ok":true}"#,
            )
        }),
    ))
    .await;
    format!("http://{address}")
}

// go: internal/handlers/media/headroom_test.go::TestHeadroomHandler_NilRepoFallsBackToDefaults
#[tokio::test]
async fn unset_settings_fall_back_to_defaults() {
    let (_dir, state) = state();
    let flags = settings(&state);
    assert_eq!(flags.url, DEFAULT_URL);
    assert!(!flags.code_aware);
    assert!(flags.kompress);

    let response = forward(
        &build_client(std::time::Duration::from_secs(5)),
        &json_upstream().await,
        &Method::GET,
        &HeaderMap::new(),
        "health",
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

// go: internal/handlers/media/headroom_test.go::TestNewHeadroomHandler_SetsClientTimeout
#[tokio::test]
async fn proxy_client_is_bounded_and_does_not_follow_redirects() {
    let slow = serve(Router::new().route(
        "/health",
        get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            "late"
        }),
    ))
    .await;
    let response = forward(
        &build_client(std::time::Duration::from_millis(100)),
        &format!("http://{slow}"),
        &Method::GET,
        &HeaderMap::new(),
        "health",
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);

    let redirector = serve(Router::new().route(
        "/health",
        get(|| async {
            (
                StatusCode::FOUND,
                [(header::LOCATION, "http://127.0.0.1:1/")],
            )
        }),
    ))
    .await;
    let response = forward(
        &build_client(std::time::Duration::from_secs(5)),
        &format!("http://{redirector}"),
        &Method::GET,
        &HeaderMap::new(),
        "health",
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FOUND);
}

// go: internal/handlers/media/headroom_test.go::TestHandleHeadroomProxy_RejectsHostlessHeadroomURL
#[tokio::test]
async fn rejects_hostless_headroom_url() {
    let response = forward(
        &build_client(std::time::Duration::from_secs(5)),
        "http:///only-path",
        &Method::GET,
        &HeaderMap::new(),
        "health",
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

// go: internal/handlers/media/headroom_test.go::TestHandleHeadroomProxy_NilClientUsesBoundedFallback
#[tokio::test]
async fn route_handler_uses_default_client_with_configured_url() {
    let (_dir, state) = state();
    let url = json_upstream().await;
    busbar_db::settings::update_settings_raw(
        &state.db,
        serde_json::json!({"headroomUrl": url}).as_object().unwrap(),
    )
    .unwrap();
    let response = proxy(
        axum::extract::State(state),
        Method::GET,
        HeaderMap::new(),
        "/api/headroom/proxy/health".parse().unwrap(),
        Bytes::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), usize::MAX).await.unwrap(),
        r#"{"ok":true}"#
    );
}

// go: internal/handlers/media/headroom_test.go::TestHandleHeadroomProxy_CapsOversizedDashboardHTML
#[tokio::test]
async fn caps_oversized_dashboard_html() {
    let address = serve(Router::new().route(
        "/dashboard",
        get(|| async {
            (
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                Body::from(vec![b'a'; 10 << 20]),
            )
        }),
    ))
    .await;
    let response = forward(
        &build_client(std::time::Duration::from_secs(30)),
        &format!("http://{address}"),
        &Method::GET,
        &HeaderMap::new(),
        "dashboard",
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.len(), 8 << 20);
}
