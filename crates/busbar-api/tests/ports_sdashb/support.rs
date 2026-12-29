//! Shared fixtures for the Go dashboard handler ports (files l..z).

#![allow(dead_code)] // included by several test targets; each target uses a different subset of the helpers

use std::{net::SocketAddr, sync::Arc};

use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode},
};
use busbar_api::ApiState;
use serde_json::Value;
use tower::ServiceExt;

#[derive(Clone, Copy)]
pub enum Group {
    Public,
    Dashboard,
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub bytes: bytes::Bytes,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    /// The session cookie value a response set, or "" when it set none.
    pub fn session_cookie(&self) -> String {
        for value in self.headers.get_all("set-cookie") {
            let value = value.to_str().unwrap_or_default();
            if let Some(rest) = value.strip_prefix("auth_token=") {
                let token = rest.split(';').next().unwrap_or_default();
                if !token.is_empty() {
                    return token.to_owned();
                }
            }
        }
        String::new()
    }
}

pub fn state() -> (tempfile::NamedTempFile, ApiState) {
    state_with_initial(None)
}

pub fn state_with_initial(initial: Option<&str>) -> (tempfile::NamedTempFile, ApiState) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let db = busbar_db::Db::open(file.path()).unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    let repo = Arc::new(busbar_db::repo::Repo::new(db.clone()));
    let mut config = busbar_core::config::Config::isolated();
    config.initial_password = initial.map(str::to_owned);
    let state = ApiState::from(busbar_api::ApiParts {
        config: Arc::new(config),
        db: db.clone(),
        repo: repo.clone(),
        auth: busbar_auth::AuthState {
            repo: repo.clone(),
            jwt_secret: Arc::from("test-secret"),
            cli_token: Arc::from("cli-secret"),
            initial_password: initial.map(Arc::from),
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

pub fn with_data_dir(state: &mut ApiState, dir: &std::path::Path) {
    let mut config = (*state.config).clone();
    config.data_dir = dir.to_owned();
    state.config = Arc::new(config);
}

pub fn request(method: &str, uri: &str, body: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(text) => {
            builder = builder.header("content-type", "application/json");
            Body::from(text.to_owned())
        }
        None => Body::empty(),
    };
    builder.body(body).unwrap()
}

pub async fn send(state: &ApiState, group: Group, request: Request<Body>) -> Resp {
    let routes = busbar_api::routes();
    let router = match group {
        Group::Public => routes.public,
        Group::Dashboard => routes.dashboard,
    };
    let response = router.with_state(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Resp {
        status,
        headers,
        bytes,
    }
}

/// One request through the dashboard group.
pub async fn call(state: &ApiState, method: &str, uri: &str, body: Option<&str>) -> Resp {
    send(state, Group::Dashboard, request(method, uri, body)).await
}

/// One request through the public group from `peer` (e.g. `127.0.0.1:41234`).
pub async fn public_from(
    state: &ApiState,
    peer: &str,
    mut req: Request<Body>,
) -> Resp {
    let addr: SocketAddr = peer.parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    send(state, Group::Public, req).await
}

/// Stores a password hash the way the dashboard does, then restores the session epoch to 0 so the
/// test sees the same starting point as a hash written straight into settings.
pub async fn store_password(state: &ApiState, password: &str) {
    busbar_auth::write_password(&state.auth, password.to_owned())
        .await
        .unwrap();
    let mut reset = serde_json::Map::new();
    reset.insert("tokenVersion".into(), Value::from(0));
    state.repo.update_settings_raw(&reset).unwrap();
}

pub fn settings_raw(state: &ApiState) -> serde_json::Map<String, Value> {
    state.repo.get_settings_raw().unwrap()
}
