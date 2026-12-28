use super::{device_poll::QoderEndpoints, routes_with_qoder_endpoints};
use crate::test_support::test_state;
use axum::{
    Router,
    extract::{Query, State},
    http::{Request, StatusCode},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

#[derive(Deserialize)]
struct PollQuery {
    nonce: String,
    verifier: String,
    challenge_method: String,
}

#[derive(Clone)]
struct CatalogState {
    calls: Arc<AtomicUsize>,
    headers: Arc<std::sync::Mutex<Option<axum::http::HeaderMap>>>,
    fail_catalog: bool,
}

async fn qoder_poll(Query(query): Query<PollQuery>) -> axum::Json<Value> {
    assert_eq!(query.nonce, "device-code");
    assert_eq!(query.verifier, "verifier");
    assert_eq!(query.challenge_method, "S256");
    axum::Json(json!({"token":"dt-new-device-token","user_id":"user-1"}))
}

async fn qoder_userinfo(headers: axum::http::HeaderMap) -> axum::Json<Value> {
    assert_eq!(
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok()),
        Some("Bearer dt-new-device-token")
    );
    axum::Json(json!({"id":"user-1","email":"user@example.com"}))
}

async fn qoder_catalog(
    State(state): State<CatalogState>,
    headers: axum::http::HeaderMap,
) -> (StatusCode, &'static str) {
    state.calls.fetch_add(1, Ordering::SeqCst);
    *state.headers.lock().unwrap() = Some(headers);
    if state.fail_catalog {
        (StatusCode::BAD_GATEWAY, "unavailable")
    } else {
        (
            StatusCode::OK,
            r#"{"chat":[{"key":"qfmodel","display_name":"Qwen3.8-Flash","enable":true}]}"#,
        )
    }
}

async fn route_login(
    fail_catalog: bool,
) -> (
    Value,
    Vec<busbar_db::repo::ProviderConnection>,
    Arc<AtomicUsize>,
    Arc<std::sync::Mutex<Option<axum::http::HeaderMap>>>,
) {
    let catalog_calls = Arc::new(AtomicUsize::new(0));
    let catalog_headers = Arc::new(std::sync::Mutex::new(None));
    let qoder_state = CatalogState {
        calls: catalog_calls.clone(),
        headers: catalog_headers.clone(),
        fail_catalog,
    };
    let qoder = Router::new()
        .route("/api/v1/deviceToken/poll", get(qoder_poll))
        .route("/api/v1/userinfo", get(qoder_userinfo))
        .route("/algo/api/v2/model/list", get(qoder_catalog))
        .with_state(qoder_state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, qoder).await;
    });

    let (state, _dir) = test_state();
    let app = routes_with_qoder_endpoints(
        state.clone(),
        QoderEndpoints {
            origin: Some(origin),
        },
    );
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/oauth/device/poll")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(r#"{"provider":"qoder","device_code":"device-code","session":{"verifier":"verifier"}}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap();
    let connections = state.repo.get_provider_connections("qoder", false).unwrap();
    (body, connections, catalog_calls, catalog_headers)
}

#[tokio::test]
async fn qoder_device_login_fills_catalog_and_succeeds_when_catalog_fails() {
    let (body, connections, calls, headers) = route_login(false).await;
    assert_eq!(body["status"], "authorized");
    assert_eq!(connections.len(), 1);
    let saved: Value = serde_json::from_str(&connections[0].data).unwrap();
    assert_eq!(saved["accessToken"], "dt-new-device-token");
    assert_eq!(saved["providerSpecificData"]["userId"], "user-1");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let headers = headers.lock().unwrap().clone().unwrap();
    assert_eq!(
        headers
            .get("cosy-user")
            .and_then(|value| value.to_str().ok()),
        Some("user-1")
    );
    assert!(
        headers
            .get("cosy-machineid")
            .and_then(|value| value.to_str().ok())
            .is_some()
    );
    assert!(
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("Bearer COSY."))
    );

    let (body, connections, calls, _) = route_login(true).await;
    assert_eq!(body["status"], "authorized");
    assert_eq!(connections.len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
