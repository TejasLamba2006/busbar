//! Shared fixtures for the media test modules: a temp-db `ApiState` and a
//! loopback mock upstream.

use std::{net::SocketAddr, sync::Arc};

use axum::Router;
use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};

use crate::ApiState;

pub(crate) fn state() -> (tempfile::TempDir, ApiState) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("media.sqlite")).unwrap();
    ensure_core_schema(&db).unwrap();
    let repo = Arc::new(Repo::new(db.clone()));
    let state = ApiState::from(crate::ApiParts {
        config: Arc::new(busbar_core::config::Config::isolated()),
        db: db.clone(),
        repo: repo.clone(),
        auth: busbar_auth::AuthState {
            repo: repo.clone(),
            jwt_secret: Arc::from("test"),
            cli_token: Arc::from("test"),
            initial_password: None,
        },
        http: reqwest::Client::new(),
        token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
        process_runner: crate::system::process::default_runner(),
        chat: busbar_chat::ChatState::new(db, repo),
        console_log: crate::system::install_console_log(),
        shutdown: tokio::sync::broadcast::channel(1).0,
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    (dir, state)
}

/// Serves `app` on an ephemeral loopback port for the rest of the test.
pub(crate) async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    address
}

/// Inserts an active provider connection whose `data` JSON is `data`.
pub(crate) fn seed_connection(
    state: &ApiState,
    id: &str,
    provider: &str,
    auth_type: &str,
    priority: i64,
    data: serde_json::Value,
) {
    let data = data.as_object().cloned().unwrap_or_default();
    state
        .repo
        .create_provider_connection(id, provider, auth_type, id, Some(priority), &data)
        .unwrap();
}

/// Hand-built multipart body: `(name, filename, content-type, bytes)` parts.
pub(crate) fn multipart(parts: &[(&str, Option<&str>, &[u8])]) -> (String, Vec<u8>) {
    let boundary = "test-boundary-busbar";
    let mut body = Vec::new();
    for (name, filename, value) in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match filename {
            Some(filename) => body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                )
                .as_bytes(),
            ),
            None => body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            ),
        }
        body.extend_from_slice(value);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// Drives `router` with one request and returns `(status, headers, body)`.
pub(crate) async fn call(
    router: Router<ApiState>,
    state: &ApiState,
    request: axum::http::Request<axum::body::Body>,
) -> (axum::http::StatusCode, axum::http::HeaderMap, Vec<u8>) {
    use tower::ServiceExt;
    let response = router
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, bytes.to_vec())
}

/// POSTs `body` to `path` on `router` with optional extra headers.
pub(crate) async fn post(
    router: Router<ApiState>,
    state: &ApiState,
    path: &str,
    content_type: &str,
    body: Vec<u8>,
    headers: &[(&str, &str)],
) -> (axum::http::StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", content_type);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    call(
        router,
        state,
        builder.body(axum::body::Body::from(body)).unwrap(),
    )
    .await
}

/// Connection `data` JSON as stored.
pub(crate) fn connection_data(state: &ApiState, id: &str) -> serde_json::Value {
    let connection = state
        .repo
        .get_provider_connection_by_id(id)
        .unwrap()
        .unwrap();
    serde_json::from_str(&connection.data).unwrap()
}

/// `(rateLimited, hasLastError, statusIsError)` of a connection.
pub(crate) fn account_state(state: &ApiState, id: &str) -> (bool, bool, bool) {
    let data = connection_data(state, id);
    (
        data["rateLimitedUntil"]
            .as_str()
            .is_some_and(|v| !v.is_empty()),
        !data["lastError"].is_null() && data.get("lastError").is_some(),
        data["status"] == "error",
    )
}

/// Connection carrying the stale unavailable state a failed attempt leaves.
pub(crate) fn seed_stale_account(state: &ApiState, id: &str, provider: &str, base_url: &str) {
    seed_connection(
        state,
        id,
        provider,
        "apikey",
        1,
        serde_json::json!({
            "apiKey": format!("test-key-{id}"),
            "baseUrl": base_url,
            "status": "error",
            "lastError": {"status": 429, "message": "temporarily unavailable"},
            "testStatus": "unavailable",
        }),
    );
}
