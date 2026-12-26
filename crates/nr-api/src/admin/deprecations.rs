use crate::ApiState;
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/models/deprecations", get(list))
}

#[derive(Deserialize)]
struct Params {
    provider: Option<String>,
}

async fn list(State(state): State<ApiState>, Query(params): Query<Params>) -> Response {
    let provider = params.provider.unwrap_or_default().trim().to_owned();
    match state.repo.list_model_deprecations(&provider) {
        Ok(deprecations) => (
            StatusCode::OK,
            Json(json!({"provider":provider,"deprecations":deprecations})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}
