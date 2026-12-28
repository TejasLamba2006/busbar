use super::network_health::{test_all, test_all_status, test_pool};
use crate::ApiState;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/proxy-pools", get(pools).post(create_pool))
        .route(
            "/api/proxy-pools/test-all",
            get(test_all_status).post(test_all),
        )
        .route(
            "/api/proxy-pools/{id}",
            put(update_pool).delete(delete_pool),
        )
        .route("/api/proxy-pools/{id}/test", post(test_pool))
        .route(
            "/api/blocked-ips",
            get(blocked).post(block_ip).delete(unblock_ip),
        )
}
fn proxy_pool_bindings(state: &ApiState) -> Result<HashMap<String, usize>, busbar_db::Error> {
    let mut counts = HashMap::new();
    let mut rotating = false;
    for connection in state.repo.get_provider_connections("", false)? {
        let Ok(data) = serde_json::from_str::<Value>(&connection.data) else {
            continue;
        };
        let id = data.get("proxyPoolId").and_then(Value::as_str).or_else(|| {
            data.get("providerSpecificData")
                .and_then(|value| value.get("proxyPoolId"))
                .and_then(Value::as_str)
        });
        if let Some(id) = id {
            rotating |= busbar_chat::proxy_pool::connection_pool_rotation(id).is_some();
            *counts.entry(id.to_owned()).or_default() += 1;
        }
    }
    let settings = busbar_db::settings::get_settings(&state.db)?;
    for (provider, strategy) in settings.provider_strategies {
        if busbar_db::repo::is_proxy_pool_rotation(&strategy.proxy_rotate_strategy)
            && busbar_providers::registry::get(provider.as_str()).is_some_and(|config| config.no_auth)
        {
            rotating = true
        }
        if !strategy.proxy_pool_id.is_empty() && strategy.proxy_pool_id != "__none__" {
            *counts.entry(strategy.proxy_pool_id).or_default() += 1
        }
    }
    if rotating {
        for id in state.repo.active_pool_ids()?.iter() {
            counts.entry(id.clone()).or_insert(1);
        }
    }
    Ok(counts)
}
fn error(status: StatusCode, message: impl Into<String>) -> Response {
    crate::media::error_json::json_error(status, message)
}
async fn parse<T: for<'de> Deserialize<'de>>(body: Body) -> Result<T, Response> {
    let bytes = to_bytes(body, 1024 * 1024)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "failed to read body"))?;
    serde_json::from_slice(&bytes).map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON"))
}
async fn pools(
    State(state): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    match state.repo.list_proxy_pool_rows() {
        Ok(mut pools) => {
            if query
                .get("includeUsage")
                .is_some_and(|value| value == "true")
            {
                let bindings = match proxy_pool_bindings(&state) {
                    Ok(value) => value,
                    Err(error_) => {
                        return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string());
                    }
                };
                for pool in &mut pools {
                    let id = pool.get("id").and_then(Value::as_str).unwrap_or_default();
                    let bound = bindings.get(id).copied().unwrap_or_default();
                    pool.insert("boundConnectionCount".into(), Value::from(bound));
                }
            }
            (StatusCode::OK, Json(json!({"proxyPools": pools}))).into_response()
        }
        Err(error_) => error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
    }
}
async fn create_pool(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let Ok(body) = to_bytes(request.into_body(), 1024 * 1024).await else {
        return error(StatusCode::BAD_REQUEST, "failed to read body");
    };
    let data = match super::network_validate::validate_create(&body) {
        Ok(data) => data,
        Err(failure) => return super::network_validate::error_response(&failure),
    };
    match state.repo.insert_proxy_pool_data(&data) {
        Ok(created) => (StatusCode::OK, Json(created)).into_response(),
        Err(error_) => error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
    }
}
async fn update_pool(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing proxy pool id");
    }
    let Ok(body) = to_bytes(request.into_body(), 1024 * 1024).await else {
        return error(StatusCode::BAD_REQUEST, "failed to read body");
    };
    let existing = match state.repo.get_proxy_pool(&id) {
        Ok(Some(pool)) => pool,
        Ok(None) => return error(StatusCode::NOT_FOUND, "proxy pool not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let updates = match super::network_validate::validate_update(&body, &existing) {
        Ok(updates) => updates,
        Err(failure) => return super::network_validate::error_response(&failure),
    };
    if let Err(e) = state.repo.update_proxy_pool_fields(&id, &updates) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    (StatusCode::OK, Json(json!({"success": true}))).into_response()
}
async fn delete_pool(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    let bindings = match proxy_pool_bindings(&state) {
        Ok(value) => value,
        Err(error_) => return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
    };
    let bound = bindings.get(&id).copied().unwrap_or_default();
    if bound > 0 {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error":"Proxy pool is currently in use","boundConnectionCount":bound})),
        )
            .into_response();
    }
    match state.repo.delete_proxy_pool(&id) {
        Ok(()) => (StatusCode::OK, Json(json!({"success": true}))).into_response(),
        Err(error_) => error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
    }
}
async fn blocked(State(state): State<ApiState>) -> Response {
    match state.repo.list_blocked_ips() {
        Ok(entries) => (StatusCode::OK, Json(json!({"blocked": entries}))).into_response(),
        Err(error_) => error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
    }
}
#[derive(Deserialize)]
struct Block {
    ip: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    reason: String,
}
async fn block_ip(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let req = match parse::<Block>(request.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if req.ip.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing ip");
    }
    match state
        .repo
        .block_ip(&req.ip, &req.country, &req.reason, "dashboard")
    {
        Ok(entry) => (StatusCode::CREATED, Json(entry)).into_response(),
        Err(_) => error(StatusCode::BAD_REQUEST, "invalid ip"),
    }
}
async fn unblock_ip(
    State(state): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(ip) = query.get("ip") else {
        return error(StatusCode::BAD_REQUEST, "missing ip");
    };
    match ip.parse::<std::net::IpAddr>() {
        Ok(address) => match state.repo.unblock_ip(ip) {
            Ok(()) => (
                StatusCode::OK,
                Json(json!({"unblocked": address.to_string()})),
            )
                .into_response(),
            Err(error_) => error(StatusCode::BAD_REQUEST, error_.to_string()),
        },
        Err(_) => error(StatusCode::BAD_REQUEST, "invalid ip"),
    }
}
