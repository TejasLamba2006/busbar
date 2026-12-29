//! Dashboard administration API, ported from the Go dashboard handlers.

#[cfg(test)]
mod api3_guardrails_tests;
pub mod audit_record;
mod chaos;
mod combos;
pub(crate) mod combos_extra;
pub(crate) mod combos_prune;
mod combos_family;
mod combos_presets;
mod combos_test_models;
mod currency;
pub(crate) mod default_combos;
mod deprecations;
mod extended;
mod guardrails_prompts;
mod jailbreak;
pub mod jailbreak_sync;
mod key_templates;
pub mod keys;
mod keys_support;
mod logo;
mod monitoring;
pub(crate) mod model_health;
mod network;
pub(crate) mod notifications;
mod network_health;
mod network_validate;
mod normalization;
mod policies;
mod pricing;
mod prompts;
mod security;
mod settings;
pub use settings::{load_model_caps_overrides, push_user_pricing};
mod settings_extra;
mod settings_validate;
mod tokensaver;
mod vault;

#[cfg(test)]
mod go_tests;
#[cfg(test)]
#[path = "ports_sdasha/mod.rs"]
mod ports_sdasha;
#[cfg(test)]
mod ports_pool_c10;
#[cfg(test)]
pub(crate) mod test_support;

use axum::Router;

use crate::ApiState;

pub fn dashboard_routes() -> Router<ApiState> {
    keys::routes()
        .merge(key_templates::routes())
        .merge(combos::routes())
        .merge(combos_extra::routes())
        .merge(combos_presets::routes())
        .merge(combos_test_models::routes())
        .merge(policies::routes())
        .merge(pricing::routes())
        .merge(guardrails_prompts::routes())
        .merge(network::routes())
        .merge(settings::routes())
        .merge(settings_extra::routes())
        .merge(currency::routes())
        .merge(prompts::routes())
        .merge(extended::routes())
        .merge(jailbreak::routes())
        .merge(security::routes())
        .merge(deprecations::routes())
        .merge(tokensaver::routes())
        .merge(vault::routes())
        .merge(logo::routes())
        .merge(chaos::routes())
        .merge(monitoring::routes())
        .merge(notifications::routes())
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

#[cfg(test)]
mod tests {
    use super::dashboard_routes;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use tower::ServiceExt;

    fn test_state() -> (tempfile::NamedTempFile, crate::ApiState) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = Db::open(file.path()).unwrap();
        ensure_core_schema(&db).unwrap();
        let repo = Arc::new(Repo::new(db.clone()));
        let config = Arc::new(busbar_core::config::Config::isolated());
        let state = crate::ApiState::from(crate::ApiParts {
            config,
            db: db.clone(),
            repo: repo.clone(),
            auth: busbar_auth::AuthState {
                repo: repo.clone(),
                jwt_secret: Arc::from("test-secret"),
                cli_token: Arc::from("cli-secret"),
                initial_password: None,
            },
            http: reqwest::Client::new(),
            token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
            process_runner: crate::system::process::default_runner(),
            chat: busbar_chat::ChatState::new(db, repo),
            console_log: crate::system::install_console_log(),
            shutdown: tokio::sync::broadcast::channel(1).0,
            draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        (file, state)
    }
    async fn request(
        state: crate::ApiState,
        method: &str,
        uri: &str,
        payload: Option<Value>,
    ) -> (StatusCode, Value) {
        let builder = Request::builder().method(method).uri(uri);
        let body = payload.map_or_else(Body::empty, |value| Body::from(value.to_string()));
        let response = dashboard_routes()
            .with_state(state)
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
    #[tokio::test]
    async fn admin_routes_register_go_dashboard_route_families() {
        let (_file, state) = test_state();
        let app = dashboard_routes().with_state(state);
        for uri in [
            "/api/keys",
            "/api/combos",
            "/api/combos/presets?source=bogus",
            "/api/proxy-pools/test-all",
            "/api/jailbreak/sync/sources",
            "/api/settings",
            "/api/teams",
            "/api/plans",
            "/api/guardrails/policies",
            "/api/models/deprecations",
            "/api/tokensaver/rtk/filters",
        ] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_ne!(
                response.status(),
                StatusCode::NOT_FOUND,
                "missing route {uri}"
            );
        }
    }
    #[tokio::test]
    async fn admin_settings_normalize_branding_and_nav_visibility() {
        let (_file, state) = test_state();
        let (status,payload)=request(state.clone(),"PUT","/api/settings",Some(json!({"appName":"  " ,"appLogoUrl":"//evil.example/logo.png","loginLogo":"https://example.com/login.png","navVisibility":{"hidden":["settings"," QUOTA ","quota","Invalid id"],"order":["settings","usage","usage"]}}))).await;
        assert_eq!(status, StatusCode::OK);
        assert!(payload.get("appName").is_none());
        assert!(payload.get("appLogoUrl").is_none());
        assert_eq!(payload["loginLogo"], "https://example.com/login.png");
        assert_eq!(
            payload["navVisibility"],
            json!({"hidden":["quota"],"order":["settings","usage"]})
        );
    }
}
