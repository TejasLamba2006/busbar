//! `POST /api/models/sync` (Go `models_sync.go`): re-reads each active connection's upstream
//! catalogue and clears the deprecation badge of every model the provider still publishes.
//! A model the catalogue omits is never badged: catalogues are often partial.

use std::collections::{HashMap, HashSet};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};

use crate::{ApiState, media::error_json::json_error};

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/models/sync", post(sync_models))
}

/// Model ids a connection's upstream publishes, keyed like deprecations. `Ok(None)` means the
/// provider has no catalogue endpoint, which is a property of the provider, not a failed sync.
async fn fetch_live_model_ids(
    state: &ApiState,
    provider: &str,
    connection_id: &str,
) -> Result<Option<HashSet<String>>, String> {
    // The sync exists to re-read the catalogue, so it must not be answered from the cache.
    super::models_catalog_cache::LIVE.invalidate(connection_id);
    let response = super::models_list::write_connection_models(
        State(state.clone()),
        Path(connection_id.to_owned()),
    )
    .await
    .into_response();
    let status = response.status();
    if status == StatusCode::BAD_REQUEST {
        return Ok(None);
    }
    let body = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .map_err(|error| error.to_string())?;
    if status != StatusCode::OK {
        return Err(format!(
            "catalogue unavailable: {}",
            String::from_utf8_lossy(&body).trim()
        ));
    }
    let parsed: Value = serde_json::from_slice(&body)
        .map_err(|error| format!("invalid catalogue response: {error}"))?;
    let live = parsed
        .get("models")
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|model| {
                    let id = model
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .or_else(|| model.get("model").and_then(Value::as_str))
                        .filter(|id| !id.is_empty())?;
                    Some(busbar_db::repo::deprecation_key(provider, id))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(live))
}

async fn sync_models(
    State(state): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let provider = query.get("provider").map_or("", |value| value.trim());
    let connections = match state.repo.get_provider_connections_in_scope(provider, true, None) {
        Ok(connections) => connections,
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    if connections.is_empty() {
        return json_error(StatusCode::NOT_FOUND, "no active connections to sync");
    }
    let (mut synced, mut failed, mut skipped, mut revived) = (0, 0, 0, 0);
    let mut last_error = String::new();
    for connection in &connections {
        let live = match fetch_live_model_ids(&state, &connection.provider, &connection.id).await {
            Ok(Some(live)) => live,
            Ok(None) => {
                skipped += 1;
                continue;
            }
            Err(error) => {
                failed += 1;
                tracing::warn!(provider = %connection.provider, conn = %connection.id, %error, "models-sync catalogue unreachable");
                last_error = error;
                continue;
            }
        };
        if live.is_empty() {
            continue;
        }
        match state.repo.retain_live_models(&connection.provider, &live) {
            Ok(cleared) => {
                synced += 1;
                revived += cleared;
            }
            Err(error) => {
                failed += 1;
                last_error = error.to_string();
            }
        }
    }
    if synced == 0 && skipped == 0 && failed > 0 {
        return json_error(
            StatusCode::BAD_GATEWAY,
            format!("model sync failed: {last_error}"),
        );
    }
    Json(json!({
        "success": true,
        "provider": provider,
        "synced": synced,
        "failed": failed,
        "skipped": skipped,
        "revived": revived,
        "lastError": last_error,
        "catalogState": {"running": false, "modelCount": 0},
    }))
    .into_response()
}
