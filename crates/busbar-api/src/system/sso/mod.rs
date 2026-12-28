//! Adapts the public and dashboard SSO routers to ApiState.

use axum::{Router, extract::FromRef};
use busbar_auth::sso::SsoState;

use crate::ApiState;

impl FromRef<ApiState> for SsoState {
    fn from_ref(state: &ApiState) -> Self {
        Self {
            repo: state.repo.clone(),
            http: state.http.clone(),
            auth: state.auth.clone(),
        }
    }
}

pub(super) fn dashboard_routes() -> Router<ApiState> {
    busbar_auth::sso::dashboard_routes::<ApiState>()
}

pub(super) fn public_routes() -> Router<ApiState> {
    busbar_auth::sso::public_routes::<ApiState>()
}
