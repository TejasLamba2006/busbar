//! OAuth authorization-code and PKCE route handlers: thin glue from HTTP to the flow modules.

use super::{
    authcode,
    cline::{self, ClineEndpoints},
    google::{self, AGY_ACP, ANTIGRAVITY, GoogleEndpoints},
    pkce_core,
};
use axum::{
    Router,
    body::Bytes,
    extract::{Query, State},
    http::HeaderMap,
    response::Response,
};
use busbar_api::ApiState;
use busbar_auth::client_routes::Principal;
use std::collections::HashMap;

#[path = "pkce_special.rs"]
mod pkce_special;
#[path = "pkce_zed.rs"]
mod pkce_zed;

pub fn routes(state: ApiState) -> Router {
    Router::new()
        .route(
            "/api/oauth/pkce/authorize",
            axum::routing::get(pkce_authorize),
        )
        .route(
            "/api/oauth/pkce/exchange",
            axum::routing::post(pkce_exchange),
        )
        .route(
            "/api/oauth/authcode/authorize",
            axum::routing::get(authcode_authorize),
        )
        .route(
            "/api/oauth/authcode/exchange",
            axum::routing::post(authcode_exchange),
        )
        .route(
            "/api/oauth/antigravity/authorize",
            axum::routing::get(antigravity_authorize),
        )
        .route(
            "/api/oauth/agy-acp/authorize",
            axum::routing::get(agy_acp_authorize),
        )
        .route(
            "/api/oauth/antigravity/exchange",
            axum::routing::post(antigravity_exchange),
        )
        .route(
            "/api/oauth/agy-acp/exchange",
            axum::routing::post(agy_acp_exchange),
        )
        .route(
            "/api/oauth/cline/authorize",
            axum::routing::get(cline_authorize),
        )
        .route(
            "/api/oauth/cline/exchange",
            axum::routing::post(cline_exchange),
        )
        .route(
            "/api/oauth/zed/authorize",
            axum::routing::get(pkce_zed::authorize),
        )
        .route(
            "/api/oauth/zed/exchange",
            axum::routing::post(pkce_zed::exchange),
        )
        .route(
            "/api/oauth/{provider}/device-start",
            axum::routing::post(pkce_special::device_start),
        )
        .route(
            "/api/oauth/{provider}/device-poll",
            axum::routing::post(pkce_special::device_poll),
        )
        .route(
            "/api/oauth/{provider}/device/start",
            axum::routing::post(pkce_special::device_start),
        )
        .route(
            "/api/oauth/{provider}/device/poll",
            axum::routing::post(pkce_special::device_poll),
        )
        .with_state(state.clone())
        .merge(pkce_special::routes(state))
}

fn request_redirect(
    query: &std::collections::HashMap<String, String>,
    headers: &axum::http::HeaderMap,
    _uri: &axum::http::Uri,
) -> String {
    super::redirect::callback_redirect_uri(query.get("redirect_uri").map(String::as_str), headers)
}

async fn pkce_authorize(
    State(state): State<ApiState>,
    principal: Principal,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let provider = query.get("provider").map(String::as_str).unwrap_or_default();
    if let Some(refusal) = pkce_core::client_refusal(&principal, provider) {
        return refusal;
    }
    pkce_core::authorize(&state, &pkce_core::pkce_lookup, &query, &headers).await
}

async fn pkce_exchange(
    State(state): State<ApiState>,
    principal: Principal,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    pkce_core::exchange(&state, &pkce_core::pkce_lookup, &body, &headers, principal).await
}

async fn authcode_authorize(
    State(state): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    authcode::authorize(&state, &authcode::authcode_lookup, &query, &headers)
}

async fn authcode_exchange(
    State(state): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    authcode::exchange(&state, &authcode::authcode_lookup, &body, &headers).await
}

async fn antigravity_authorize(
    State(state): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    google::authorize(&query, state.config.port, ANTIGRAVITY, &GoogleEndpoints::default())
}

async fn agy_acp_authorize(
    State(state): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    google::authorize(&query, state.config.port, AGY_ACP, &GoogleEndpoints::default())
}

async fn antigravity_exchange(State(state): State<ApiState>, body: Bytes) -> Response {
    google::exchange(&state, ANTIGRAVITY, &body, &GoogleEndpoints::default()).await
}

async fn agy_acp_exchange(State(state): State<ApiState>, body: Bytes) -> Response {
    google::exchange(&state, AGY_ACP, &body, &GoogleEndpoints::default()).await
}

async fn cline_authorize(
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    cline::authorize(&query, &headers, &ClineEndpoints::default())
}

async fn cline_exchange(
    State(state): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    cline::exchange(&state, &body, &headers, &ClineEndpoints::default()).await
}

#[cfg(test)]
#[path = "pkce_tests.rs"]
mod tests;
