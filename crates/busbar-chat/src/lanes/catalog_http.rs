//! Models.dev catalog sync endpoints.

use axum::{
    Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;

use crate::{ChatState, lanes::catalog_sync};

pub fn catalog_routes() -> Router<ChatState> {
    Router::new().route("/api/models/catalog-sync", get(status).post(sync))
}

async fn status(State(_state): State<ChatState>) -> Response {
    (StatusCode::OK, axum::Json(catalog_sync::status())).into_response()
}

async fn sync(State(state): State<ChatState>) -> Response {
    match catalog_sync::sync(&state).await {
        Ok(()) => {
            let current = catalog_sync::status();
            (
                StatusCode::OK,
                axum::Json(json!({
                    "success": true,
                    "result": {"syncedAt": current.last_sync, "modelCount": current.model_count},
                })),
            )
                .into_response()
        }
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({"error": error})),
        )
            .into_response(),
    }
}
