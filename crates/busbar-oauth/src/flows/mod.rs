//! Provider OAuth login/import flows, one module per slice.

use axum::Router;
use busbar_api::ApiState;

mod agentastic;
#[cfg(test)]
mod agentastic_tests;
mod authcode;
#[cfg(test)]
mod authcode_tests;
mod autoclaw_loopback;
pub(crate) mod cline;
#[cfg(test)]
mod cline_tests;
mod device;
mod google;
mod google_ai_plan;
mod google_eligibility;
#[cfg(test)]
mod google_tests;
mod import_codex;
mod import_misc;
mod kiro_social;
mod loopback;
mod loopback_routes;
mod perch;
#[cfg(test)]
mod perch_tests;
mod pkce;
pub(crate) mod pkce_core;
mod redirect;

/// Random alphanumeric id suffix (Go `randomString`).
pub(crate) fn random_id(length: usize) -> String {
    pkce_core::random_string(length)
}

pub fn dashboard_routes(state: ApiState) -> Router {
    device::routes(state.clone())
        .merge(pkce::routes(state.clone()))
        .merge(import_codex::routes(state.clone()))
        .merge(google_ai_plan::routes(state.clone()))
        .merge(kiro_social::routes(state.clone()))
        .merge(perch::routes(state.clone()))
        .merge(import_misc::routes(state))
}
