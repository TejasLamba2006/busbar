use crate::ApiState;
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;
use std::time::SystemTime;

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/security/lockouts", get(lockouts).post(unlock))
}

fn error(status: StatusCode, message: &str) -> Response {
    crate::media::error_json::json_error(status, message)
}

async fn lockouts() -> Response {
    let lockouts = busbar_auth::list_login_lockouts(SystemTime::now());
    (StatusCode::OK, Json(json!({"lockouts": lockouts}))).into_response()
}

#[derive(Deserialize)]
struct Unlock {
    action: String,
    ip: Option<String>,
}

async fn unlock(State(_state): State<ApiState>, body: Body) -> Response {
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let request = match serde_json::from_slice::<Unlock>(&bytes) {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    if request.action != "unlock" {
        return error(StatusCode::BAD_REQUEST, "unknown action");
    }
    let ip = request.ip.unwrap_or_default().trim().to_owned();
    if ip.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing ip");
    }
    busbar_auth::clear_login_lockout(&ip);
    (StatusCode::OK, Json(json!({"unlocked": ip}))).into_response()
}
