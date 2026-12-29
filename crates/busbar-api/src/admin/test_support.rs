//! Shared fixtures for the Go-parity tests under `go_tests/`.

use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};
use serde_json::Value;
use tower::ServiceExt;

pub(crate) fn test_state() -> (tempfile::NamedTempFile, crate::ApiState) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let db = Db::open(file.path()).unwrap();
    ensure_core_schema(&db).unwrap();
    let repo = Arc::new(Repo::new(db.clone()));
    let config = Arc::new(busbar_core::config::Config::isolated());
    let state = crate::ApiState::from(crate::ApiParts {
        config,
        db: db.clone(),
        repo: repo.clone(),
        auth: busbar_auth::AuthState {
            repo: repo.clone(),
            jwt_secret: Arc::from("test-secret"),
            cli_token: Arc::from("cli-secret"),
            initial_password: None,
        },
        http: reqwest::Client::new(),
        token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
        process_runner: crate::system::process::default_runner(),
        chat: busbar_chat::ChatState::new(db.clone(), repo.clone()),
        console_log: crate::system::install_console_log(),
        shutdown: tokio::sync::broadcast::channel(1).0,
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    (file, state)
}

/// Sends one request through the whole dashboard group; the body is JSON text.
pub(crate) async fn call(
    state: &crate::ApiState,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let (status, bytes) = call_raw(state, method, uri, body).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub(crate) async fn call_raw(
    state: &crate::ApiState,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, bytes::Bytes) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(text) => {
            builder = builder.header("content-type", "application/json");
            Body::from(text.to_owned())
        }
        None => Body::empty(),
    };
    let (status, _, bytes) = send(state, builder.body(body).unwrap()).await;
    (status, bytes)
}

/// Sends `request` through the whole dashboard group and returns status, headers and body.
pub(crate) async fn send(
    state: &crate::ApiState,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, bytes::Bytes) {
    let response = crate::routes()
        .dashboard
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    (
        status,
        headers,
        to_bytes(response.into_body(), usize::MAX).await.unwrap(),
    )
}

/// Points the state's data directory (uploads, snapshots) at `dir`.
pub(crate) fn with_data_dir(state: &mut crate::ApiState, dir: &std::path::Path) {
    let mut config = (*state.config).clone();
    config.data_dir = dir.to_owned();
    state.config = Arc::new(config);
}

/// Serves `status` + `body` for any path on a loopback port; returns the base URL.
pub(crate) async fn mock_server(status: u16, body: &'static str) -> String {
    let app = axum::Router::new().fallback(move || async move {
        (
            StatusCode::from_u16(status).unwrap(),
            [("content-type", "application/json")],
            body,
        )
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    url
}

/// Sends a request that carries `body` as raw JSON to a single handler call.
pub(crate) fn json_request(method: &str, uri: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}
