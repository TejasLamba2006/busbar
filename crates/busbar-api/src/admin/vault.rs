use crate::ApiState;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/vault/status", get(status))
        .route("/api/vault/rotate", post(rotate))
}
async fn status(State(state): State<ApiState>) -> Response {
    let enabled = state.repo.vault().is_some_and(|vault| vault.enabled());
    match state.repo.vault_counts() {
        Ok((sealed, plaintext)) => (
            StatusCode::OK,
            Json(json!({"enabled":enabled,"sealedCount":sealed,"plaintextCount":plaintext})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":e.to_string()})),
        )
            .into_response(),
    }
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Rotation {
    master_key: String,
}
async fn rotate(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let Some(vault) = state.repo.vault() else {
        return error(
            StatusCode::BAD_REQUEST,
            "Credential vault is disabled. Set ROUTER_MASTER_KEY before rotating.",
        );
    };
    if !vault.enabled() {
        return error(
            StatusCode::BAD_REQUEST,
            "Credential vault is disabled. Set ROUTER_MASTER_KEY before rotating.",
        );
    }
    let bytes = match to_bytes(request.into_body(), 1024 * 1024).await {
        Ok(v) => v,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let input = if bytes.is_empty() {
        Rotation::default()
    } else {
        match serde_json::from_slice::<Rotation>(&bytes) {
            Ok(v) => v,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    };
    let key = match busbar_auth::vault::decode_master_key(&input.master_key) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    let (rewrapped, failures) = match state.repo.rewrap_connection_deks(vault.as_ref(), &key) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    if let Err(e) = vault.rotate(&key) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    (
        StatusCode::OK,
        Json(json!({"status":"ok","rewrapped":rewrapped,"failures":failures})),
    )
        .into_response()
}
fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}
