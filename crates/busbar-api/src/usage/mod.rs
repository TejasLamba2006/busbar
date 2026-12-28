//! Usage ledger, analytics, live streams, and dashboard summaries.

mod analytics;
#[cfg(test)]
mod api3_evals_tests;
#[cfg(test)]
mod api3_run_evals_tests;
mod api_keys;
mod assess;
mod assessment;
mod audit_verify;
mod by_run;
mod chart;
mod client;
pub(crate) mod credentials;
mod dashboard;
mod evals;
mod glm_reset;
#[cfg(test)]
mod go_tests;
mod history;
pub mod live;
mod logs;
mod period;
#[cfg(test)]
mod parity_tests;
mod providers;
mod quota;
mod quota_hooks;
pub use quota_hooks::claude_extra_usage_sync;
mod reset_credits;
mod stats;
mod window_cache;
#[cfg(test)]
mod ports_pool_c10;
#[cfg(test)]
mod reset_credits_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod zcode_claim;

use axum::{Router, http::StatusCode, response::Response};

use crate::ApiState;

pub use logs::record_changes;

/// Runs a handler that reads much of the ledger off the async workers, which also serve chat.
async fn blocking(work: impl FnOnce() -> Response + Send + 'static) -> Response {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| history::api_error(StatusCode::INTERNAL_SERVER_ERROR, error))
}

pub fn dashboard_routes() -> Router<ApiState> {
    history::dashboard_routes()
        .merge(logs::dashboard_routes())
        .merge(analytics::dashboard_routes())
        .merge(dashboard::dashboard_routes())
        .merge(by_run::dashboard_routes())
        .merge(api_keys::dashboard_routes())
        .merge(evals::dashboard_routes())
        .route("/api/analytics/evals", axum::routing::get(analytics::evals))
        .merge(providers::dashboard_routes())
        .merge(quota::dashboard_routes())
        .merge(assess::routes())
        .merge(reset_credits::routes())
        .merge(glm_reset::routes())
        .merge(zcode_claim::routes())
}

pub fn engine_routes() -> Router<ApiState> {
    history::engine_routes()
}

pub fn public_routes() -> Router<ApiState> {
    Router::new()
}

pub fn admin_routes() -> Router<ApiState> {
    Router::new()
}
