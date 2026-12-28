//! HTTP middleware ported from Go `internal/middleware`.

pub mod blocked_ip;
pub mod idempotency;
pub mod logging;
pub mod max_body;
pub mod ratelimit;
pub mod request_id;

use axum::{body::Body, extract::ConnectInfo, http::Request};
use std::net::SocketAddr;

/// Socket peer as `ip:port`; empty when the connection info is not attached (unit tests).
pub(crate) fn remote_addr(request: &Request<Body>) -> String {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|connect| connect.0.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::AuthState;
    use std::sync::Arc;

    /// An [`AuthState`] over a fresh SQLite file; keep the directory alive for the test.
    pub(crate) fn auth_state() -> (AuthState, tempfile::TempDir) {
        let (state, _db, dir) = auth_state_db();
        (state, dir)
    }

    /// Like [`auth_state`] but also hands back the raw database for fixtures the repo API cannot
    /// express (inactive or expired keys).
    pub(crate) fn auth_state_db() -> (AuthState, busbar_db::Db, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = busbar_db::Db::open(dir.path().join("auth.sqlite")).expect("open db");
        busbar_db::schema::ensure_core_schema(&db).expect("schema");
        let repo = Arc::new(busbar_db::repo::Repo::new(db.clone()));
        (
            AuthState {
                repo,
                jwt_secret: Arc::from("middleware-test-secret"),
                cli_token: Arc::from("cli-token-for-tests"),
                initial_password: None,
            },
            db,
            dir,
        )
    }
}
