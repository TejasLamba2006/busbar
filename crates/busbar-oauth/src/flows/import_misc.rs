//! OAuth and session flows for providers outside the dedicated Codex slice.

use axum::Router;
use axum::response::IntoResponse;
use busbar_api::ApiState;

#[path = "import_misc_autoclaw.rs"]
mod autoclaw;
#[path = "import_misc_free_pi.rs"]
mod free_pi;
#[path = "import_misc_freebuff.rs"]
mod freebuff;
#[path = "import_misc_identity.rs"]
pub(in crate::flows) mod identity;

pub fn routes(state: ApiState) -> Router {
    autoclaw::routes(state.clone())
        .merge(free_pi::routes(state.clone()))
        .merge(freebuff::routes(state.clone()))
        .merge(identity::routes(state))
}

pub(super) fn connection_id(prefix: &str, secret: &str) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(secret.as_bytes());
    format!("{prefix}-{}", hex::encode(&digest[..6]))
}

#[allow(dead_code)]
pub(super) fn save(
    state: &ApiState,
    id: &str,
    provider: &str,
    name: &str,
    data: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    state
        .repo
        .create_provider_connection(id, provider, "oauth", name, None, data)
        .map_err(|error| error.to_string())
}

pub(super) fn error(
    status: axum::http::StatusCode,
    message: impl Into<String>,
) -> axum::response::Response {
    (
        status,
        axum::Json(serde_json::json!({"error":message.into()})),
    )
        .into_response()
}
