//! Shared fixtures for the usage handler tests (stand-ins for Go's `setupTestDB`
//! and `registerStubRefresher`).

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{http::StatusCode, response::Response};
use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
use busbar_core::Error;
use busbar_resilience::fetchgate::Gate;
use serde_json::{Map, Value};

use super::{live::Endpoints, quota::UsageRuntime};
use crate::ApiState;

type RefreshFn = dyn Fn(&str, &Map<String, Value>) -> Result<RefreshedToken, Error> + Send + Sync;

/// Records every refresh call and answers through a closure.
pub(super) struct StubRefresher {
    answer: Box<RefreshFn>,
    pub calls: Mutex<Vec<(String, Map<String, Value>)>>,
}

impl StubRefresher {
    pub fn new(
        answer: impl Fn(&str, &Map<String, Value>) -> Result<RefreshedToken, Error>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            answer: Box::new(answer),
            calls: Mutex::default(),
        })
    }

    pub fn count(&self) -> usize {
        self.calls.lock().expect("calls").len()
    }

    /// Refresh tokens spent, in order.
    pub fn spent(&self) -> Vec<String> {
        self.calls
            .lock()
            .expect("calls")
            .iter()
            .map(|(_, request)| {
                request
                    .get("refreshToken")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }
}

#[async_trait]
impl TokenRefresher for StubRefresher {
    async fn refresh(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, Error> {
        self.calls
            .lock()
            .expect("calls")
            .push((provider.to_owned(), connection.clone()));
        (self.answer)(provider, connection)
    }
}

pub(super) fn token(access: &str, refresh: Option<&str>, expires_in: i64) -> RefreshedToken {
    RefreshedToken {
        access_token: access.into(),
        refresh_token: refresh.map(str::to_owned),
        expires_at: (expires_in > 0).then(|| chrono::Utc::now().timestamp() + expires_in),
        extra: Map::new(),
    }
}

pub(super) fn state_with(refresher: Option<Arc<StubRefresher>>) -> (tempfile::TempDir, ApiState) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = busbar_db::Db::open(dir.path().join("api.sqlite")).expect("db");
    busbar_db::schema::ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(busbar_db::repo::Repo::new(db.clone()));
    let auth = busbar_auth::AuthState {
        repo: repo.clone(),
        jwt_secret: Arc::from("s"),
        cli_token: Arc::from("t"),
        initial_password: None,
    };
    let token_refresher: Arc<dyn TokenRefresher> = match refresher {
        Some(stub) => stub,
        None => Arc::new(busbar_auth::token_refresh::NoRefresher),
    };
    let state = ApiState::from(crate::ApiParts {
        config: Arc::new(busbar_core::config::Config::isolated()),
        db: db.clone(),
        repo: repo.clone(),
        auth,
        http: reqwest::Client::new(),
        token_refresher: token_refresher.clone(),
        // One database and one refresher, as in the server: refresh goes through the chat state.
        chat: busbar_chat::ChatState::new(db.clone(), repo.clone())
            .with_token_refresher(token_refresher.clone()),
        console_log: crate::system::install_console_log(),
        shutdown: tokio::sync::broadcast::channel(1).0,
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        process_runner: crate::system::process::default_runner(),
    });
    (dir, state)
}

pub(super) fn state() -> (tempfile::TempDir, ApiState) {
    state_with(None)
}

/// Inserts one active connection row.
pub(super) fn seed(state: &ApiState, id: &str, provider: &str, auth_type: &str, data: &Value) {
    seed_raw(state, id, provider, auth_type, &data.to_string());
}

pub(super) fn seed_raw(state: &ApiState, id: &str, provider: &str, auth_type: &str, data: &str) {
    let stamp = chrono::Utc::now().to_rfc3339();
    state
        .repo
        .db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO providerConnections (id, provider, authType, name, priority, isActive, data, createdAt, updatedAt) VALUES (?, ?, ?, ?, 1, 1, ?, ?, ?)",
                rusqlite::params![id, provider, auth_type, id, data, stamp, stamp],
            )
            .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("seed connection");
}

/// The row's `data` blob as an object.
pub(super) fn stored(state: &ApiState, id: &str) -> Map<String, Value> {
    let conn = state
        .repo
        .get_provider_connection_by_id(id)
        .expect("read")
        .expect("row exists");
    serde_json::from_str::<Value>(&conn.data)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub(super) fn updated_at(state: &ApiState, id: &str) -> String {
    state
        .repo
        .get_provider_connection_by_id(id)
        .expect("read")
        .expect("row exists")
        .updated_at
}

/// A runtime with a test-sized pacing gap instead of the production 250ms.
pub(super) fn runtime(endpoints: Endpoints, gap: Duration) -> UsageRuntime {
    UsageRuntime {
        endpoints,
        gate: Gate::new(gap, Duration::ZERO),
    }
}

pub(super) async fn body_json(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub(super) async fn read_usage(
    state: &ApiState,
    runtime: &UsageRuntime,
    id: &str,
) -> (StatusCode, Value) {
    body_json(super::quota::usage_response(state, runtime, id).await).await
}

pub(super) fn has_quota_row(body: &Value, name: &str) -> bool {
    body.get("quotas").and_then(|q| q.get(name)).is_some()
}
