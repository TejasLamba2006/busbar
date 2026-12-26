mod console_log;
mod database_export;
#[cfg(test)]
mod p1_console_log_tests;
pub use database_export::export_payload;
pub use database_export::auto_backup_pass;
#[cfg(test)]
pub use snapshot::{is_complete, snapshot_sequence, write_snapshot};
mod database_maintenance;
mod health;
mod playground;
pub mod process;
mod restart;
mod setup;
mod skills;
pub mod snapshot;
#[cfg(test)]
mod snapshot_tests;
#[cfg(test)]
#[path = "ports_lp_dash_c.rs"]
mod ports_lp_dash_c;
pub(crate) mod sso;
mod suggested_models;
pub mod tunnel;
mod tunnels;
mod updater;

use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::post};
use serde_json::json;

use crate::ApiState;

pub use console_log::{
    ConsoleEntry, ConsoleLog, ConsoleLogLayer, install_console_log, level_filter,
};
pub use updater::{
    RestartHook, Supervisor, auto_apply_allowed, register_restart_hook,
    request_restart_after_drain, run_after_drain,
};

pub fn public_routes() -> Router<ApiState> {
    Router::new()
        .merge(updater::public_routes())
        .merge(sso::public_routes())
        .route(
            "/api/setup",
            axum::routing::get(setup::get_setup).post(setup::post_setup),
        )
        .route("/api/auth/reset-password", post(setup::reset_password))
}

pub fn engine_routes() -> Router<ApiState> {
    Router::new()
}

pub fn dashboard_routes() -> Router<ApiState> {
    Router::new()
        .merge(database_maintenance::routes())
        .merge(database_export::routes())
        .merge(playground::routes())
        .merge(console_log::routes())
        .merge(suggested_models::routes())
        .merge(skills::routes())
        .merge(tunnels::routes())
        .merge(sso::dashboard_routes())
        .route("/api/health/nodes", axum::routing::get(health_nodes))
        .route("/api/system/restart", post(restart::restart))
}

pub fn admin_routes() -> Router<ApiState> {
    Router::new()
        .merge(updater::admin_routes())
        .route("/api/version/shutdown", post(shutdown))
}

async fn health_nodes() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({"localNodes":health::node_health().snapshot()})),
    )
}

pub async fn spawn_health(state: ApiState) {
    health::spawn(state).await;
}

async fn shutdown(State(state): State<ApiState>) -> impl IntoResponse {
    let draining = state.draining.clone();
    let shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        draining.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = shutdown.send(());
    });
    (
        StatusCode::OK,
        Json(json!({"success":true,"message":"Shutting down..."})),
    )
}
