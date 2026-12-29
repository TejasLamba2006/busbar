//! Shared fixtures: a router over a private SQLite file plus request helpers.
#![allow(dead_code)]

use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode},
};
use busbar_api::ApiState;
use serde_json::Value;
use tower::ServiceExt;

pub fn state() -> (tempfile::NamedTempFile, ApiState) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let db = busbar_db::Db::open(file.path()).unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    let repo = Arc::new(busbar_db::repo::Repo::new(db.clone()));
    let data_dir = tempfile::tempdir().unwrap().keep();
    let mut config = busbar_core::config::Config::isolated();
    config.data_dir = data_dir;
    let state = ApiState::from(busbar_api::ApiParts {
        config: Arc::new(config),
        db: db.clone(),
        repo: repo.clone(),
        auth: busbar_auth::AuthState {
            repo: repo.clone(),
            jwt_secret: Arc::from("dashboard-auth-test-secret"),
            cli_token: Arc::from("cli-token"),
            initial_password: None,
        },
        http: reqwest::Client::new(),
        token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
        process_runner: busbar_api::system::process::default_runner(),
        chat: busbar_chat::ChatState::new(db, repo),
        console_log: busbar_api::system::install_console_log(),
        shutdown: tokio::sync::broadcast::channel(1).0,
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    (file, state)
}

pub async fn send(
    state: &ApiState,
    request: Request<Body>,
) -> (StatusCode, HeaderMap, bytes::Bytes) {
    let response = busbar_api::routes()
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

pub async fn call_raw(
    state: &ApiState,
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

pub async fn call(
    state: &ApiState,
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

/// Serves `handler` for every path on a loopback port; returns the base URL.
pub async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    url
}

/// Serves a fixed `status` + JSON `body` for any path.
pub async fn mock_server(status: u16, body: &'static str) -> String {
    serve(axum::Router::new().fallback(move || async move {
        (
            StatusCode::from_u16(status).unwrap(),
            [("content-type", "application/json")],
            body,
        )
    }))
    .await
}

pub fn set_settings(state: &ApiState, value: Value) {
    state
        .repo
        .update_settings_raw(value.as_object().unwrap())
        .unwrap();
}

pub fn seed_connection(state: &ApiState, id: &str, provider: &str, auth_type: &str, data: Value) {
    state
        .repo
        .create_provider_connection(id, provider, auth_type, id, None, data.as_object().unwrap())
        .unwrap();
}

/// Runs one SQL statement with `params` against the state's database.
pub fn exec(state: &ApiState, sql: &str, params: &[&dyn rusqlite::ToSql]) {
    state
        .db
        .with(|conn| {
            conn.execute(sql, params)
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        })
        .unwrap();
}

/// Inserts one active `providerConnections` row keyed `c-<provider>`.
pub fn seed_plain_connection(state: &ApiState, provider: &str) {
    exec(
        state,
        "INSERT INTO providerConnections (id, provider, authType, name, data, createdAt, updatedAt) VALUES ('c-' || ?1, ?1, 'api-key', 'test', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        &[&provider],
    );
}

/// A custom provider node, a connection for it and one custom model under its prefix.
pub fn seed_smart_node(state: &ApiState, node_id: &str, prefix: &str, model_id: &str) {
    exec(
        state,
        "INSERT INTO providerNodes (id, type, name, data, createdAt, updatedAt) VALUES (?, 'custom', ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        &[
            &node_id,
            &node_id,
            &format!(r#"{{"prefix":"{prefix}","apiType":"openai-compatible","baseUrl":"http://127.0.0.1:1"}}"#),
        ],
    );
    seed_plain_connection(state, node_id);
    exec(
        state,
        "INSERT INTO kv (scope, key, value) VALUES ('customModels', ?, ?)",
        &[
            &format!("{prefix}|{model_id}|llm"),
            &format!(r#"{{"providerAlias":"{prefix}","id":"{model_id}","type":"llm"}}"#),
        ],
    );
}

/// The `models` column of a combo row.
pub fn combo_models_raw(state: &ApiState, id: &str) -> String {
    state.repo.get_combo_by_id(id).unwrap().unwrap_or_else(|| panic!("combo {id} not found")).models
}

/// Members of a plain (string array) combo.
pub fn combo_members(state: &ApiState, id: &str) -> Vec<String> {
    serde_json::from_str(&combo_models_raw(state, id)).unwrap()
}
