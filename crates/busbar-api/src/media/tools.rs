//! Media slice module; routes registered from `mod.rs`.

use axum::Router;

use crate::ApiState;

#[path = "headroom_lifecycle.rs"]
mod headroom_lifecycle;
#[path = "tools_cli.rs"]
mod tools_cli;
#[path = "tools_codex.rs"]
mod tools_codex;
#[path = "tools_deploy.rs"]
mod tools_deploy;
#[path = "tools_headroom.rs"]
mod tools_headroom;
#[path = "tools_hermes.rs"]
mod tools_hermes;
#[path = "tools_model_test.rs"]
mod tools_model_test;
pub use tools_headroom::start_on_boot as start_headroom_on_boot;
pub(crate) use tools_model_test::probe_for_health;
#[path = "tools_netlify.rs"]
mod tools_netlify;
#[path = "tools_pi.rs"]
mod tools_pi;
#[path = "tools_status.rs"]
mod tools_status;

pub fn routes() -> Router<ApiState> {
    tools_headroom::engine_routes().merge(tools_status::engine_routes())
}

pub fn dashboard_routes() -> Router<ApiState> {
    tools_cli::routes()
        .merge(tools_codex::routes())
        .merge(tools_deploy::routes())
        .merge(tools_headroom::routes())
        .merge(tools_hermes::routes())
        .merge(tools_model_test::routes())
        .merge(tools_netlify::routes())
        .merge(tools_pi::routes())
        .merge(tools_status::routes())
}
