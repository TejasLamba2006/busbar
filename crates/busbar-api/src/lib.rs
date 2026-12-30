//! Axum API surfaces shared by the server's authentication groups.

use std::sync::Arc;

use axum::Router;
use busbar_auth::AuthState;
use busbar_db::{Db, repo::Repo};

pub mod admin;
#[cfg(test)]
mod alloc_count;
#[cfg(test)]
mod dash_tests;
pub mod extract;
pub mod handlerutil;
#[cfg(test)]
mod handlerutil_tests;
pub mod media;
pub mod providers;
pub mod system;
pub mod usage;

/// Everything an API handler may touch. A clone copies one pointer, as with
/// [`busbar_chat::ChatState`].
#[derive(Clone)]
pub struct ApiState(Arc<ApiParts>);

impl From<ApiParts> for ApiState {
    fn from(parts: ApiParts) -> Self {
        Self(Arc::new(parts))
    }
}

impl std::ops::Deref for ApiState {
    type Target = ApiParts;

    fn deref(&self) -> &ApiParts {
        &self.0
    }
}

/// Changing a shared state changes this copy only.
impl std::ops::DerefMut for ApiState {
    fn deref_mut(&mut self) -> &mut ApiParts {
        Arc::make_mut(&mut self.0)
    }
}

#[derive(Clone)]
pub struct ApiParts {
    pub config: Arc<busbar_core::config::Config>,
    pub db: Db,
    pub repo: Arc<Repo>,
    pub auth: AuthState,
    pub http: reqwest::Client,
    pub token_refresher: Arc<dyn busbar_auth::token_refresh::TokenRefresher>,
    pub chat: busbar_chat::ChatState,
    pub console_log: system::ConsoleLog,
    pub shutdown: tokio::sync::broadcast::Sender<()>,
    pub draining: Arc<std::sync::atomic::AtomicBool>,
    pub process_runner: Arc<dyn system::process::ProcessRunner>,
}

impl ApiState {
    /// This state for one request made with `key`; see [`busbar_chat::ChatState::scoped`].
    pub(crate) fn scoped(&self, key: Option<&busbar_db::repo::ApiKey>) -> Self {
        let mut scoped = self.clone();
        scoped.chat = self.chat.scoped(key);
        scoped
    }

    /// The client account whose connections this state may use, `None` for the operator's.
    pub(crate) fn client_id(&self) -> Option<&str> {
        self.chat.client.as_ref().map(|client| client.key_id.as_str())
    }
}

/// Router groups mounted under their matching authentication middleware.
pub struct ApiRoutes {
    pub public: Router<ApiState>,
    pub engine: Router<ApiState>,
    pub dashboard: Router<ApiState>,
    pub admin: Router<ApiState>,
}

pub fn routes() -> ApiRoutes {
    ApiRoutes {
        public: Router::new()
            .merge(admin::public_routes())
            .merge(media::public_routes())
            .merge(providers::public_routes())
            .merge(system::public_routes())
            .merge(usage::public_routes()),
        engine: Router::new()
            .merge(admin::engine_routes())
            .merge(media::engine_routes())
            .merge(providers::engine_routes())
            .merge(system::engine_routes())
            .merge(usage::engine_routes()),
        dashboard: Router::new()
            .merge(admin::dashboard_routes())
            .merge(media::dashboard_routes())
            .merge(providers::dashboard_routes())
            .merge(system::dashboard_routes())
            .merge(usage::dashboard_routes()),
        admin: Router::new()
            .merge(admin::admin_routes())
            .merge(media::admin_routes())
            .merge(providers::admin_routes())
            .merge(system::admin_routes())
            .merge(usage::admin_routes()),
    }
}
