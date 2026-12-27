//! Provider connections, provider nodes, model metadata, and credential checks.

#[cfg(test)]
mod model_inventory_tests;
#[cfg(test)]
mod api3_export_keys_tests;
#[cfg(test)]
mod api3_free_pi_warm_tests;
#[cfg(test)]
mod api3_freebuff_tests;
#[cfg(test)]
mod api3_github_catalog_tests;
#[cfg(test)]
mod auto_disable_tests;
mod autoclaw_checkin;
mod autoclaw_credits;
mod capability_probe;
mod client_rules;
mod checkin_ledger;
mod checkin_runner;
mod checkins;
#[cfg(test)]
mod checkins_tests;
mod connections;
mod custom_model_extra_body;
mod duplicate;
#[cfg(test)]
mod connections_go_tests;
#[cfg(test)]
mod p2_connection_status_tests;
#[cfg(test)]
mod dash_provider_tests;
mod free_pi_ads;
#[cfg(test)]
mod api3_free_pi_tests;
mod freebuff_ads;
#[cfg(test)]
mod go_probe_tests;
#[cfg(test)]
mod probe_c05_tests;
#[cfg(test)]
mod unwired_probe_tests;
#[cfg(test)]
mod nous_models_tests;
#[cfg(test)]
mod ports_pool_c04;
#[cfg(test)]
mod ports_pool_c10;
#[cfg(test)]
mod go_validation_tests;
#[cfg(test)]
mod go_validation_web_tests;
mod minimax_checkin;
mod model_tools;
mod models;
mod models_catalog_cache;
mod models_list;
mod models_sync;
mod node_id;
mod node_limits;
mod node_validate;
mod nodes;
mod probe;
#[cfg(test)]
mod probe_tests;
mod qoder_checkin;
#[cfg(test)]
#[path = "ports_sdasha/mod.rs"]
mod ports_sdasha;
#[cfg(test)]
mod tests;
pub(crate) mod usage_eligible;
mod validate_probe;
#[cfg(test)]
pub(crate) use connections::masked;
pub(crate) use connections::{client_active, visible_connections};
mod validation;
mod vendor_validate;
mod workbuddy_catalog;
#[cfg(test)]
#[path = "ports_lp_dash_c.rs"]
mod ports_lp_dash_c;

pub use node_limits::{provider_limiter, set_provider_limiter};

use axum::{Router, routing::post};

use crate::ApiState;

pub fn spawn_checkins(state: ApiState) {
    checkin_runner::spawn_checkins(state.clone());
    let prefetch_state = state.clone();
    tokio::spawn(async move {
        // Go `freePiAdPrefetchStartupDelay`: the first pass runs 20s after boot, then every 10 min.
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(600));
        loop {
            interval.tick().await;
            free_pi_ads::prefetch_all(&prefetch_state).await;
        }
    });
}

pub fn dashboard_routes() -> Router<ApiState> {
    connections::routes()
        .merge(checkins::routes())
        .merge(autoclaw_credits::routes())
        .merge(autoclaw_checkin::routes())
        .merge(minimax_checkin::routes())
        .merge(qoder_checkin::routes())
        .merge(freebuff_ads::routes())
        .route("/api/free-pi/ad/prefetch", post(free_pi_ads::prefetch_all_handler))
        .merge(free_pi_ads::routes())
        .merge(models::routes())
        .merge(models_list::routes())
        .merge(models_sync::routes())
        .merge(model_tools::routes())
        .merge(nodes::routes())
        .merge(node_limits::routes())
        .merge(validation::routes())
        .merge(probe::routes())
}

pub fn engine_routes() -> Router<ApiState> {
    Router::new()
}

pub fn public_routes() -> Router<ApiState> {
    Router::new()
}

pub fn admin_routes() -> Router<ApiState> {
    Router::new()
}
