//! `POST /api/providers/validate` and `/api/provider-nodes/validate` (Go `validate*.go`).

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::client_rules::{client_provider, client_psd};
use super::{node_validate, vendor_validate};
use busbar_auth::client_routes::Principal;
use crate::{ApiState, media::error_json::json_error};

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/providers/validate", post(validate_provider))
        .route(
            "/api/provider-nodes/validate",
            post(node_validate::validate_provider_node),
        )
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ValidateRequest {
    provider: String,
    api_key: String,
    provider_specific_data: Option<Map<String, Value>>,
    /// Custom JSON nodes only: saving checks configuration, a test request names its model.
    validate_only: bool,
    model_id: String,
}

async fn validate_provider(
    State(state): State<ApiState>,
    principal: Principal,
    body: axum::body::Bytes,
) -> Response {
    let mut request = if body.is_empty() {
        ValidateRequest::default()
    } else {
        match serde_json::from_slice::<ValidateRequest>(&body) {
            Ok(request) => request,
            Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    };
    if matches!(principal, Principal::Client(_)) {
        // The same providers and fields a client may save.
        if client_provider(&request.provider).is_none() {
            return json_error(StatusCode::BAD_REQUEST, "Invalid provider");
        }
        let raw = request.provider_specific_data.take().map(Value::Object);
        match client_psd(raw.as_ref()) {
            Ok(psd) => request.provider_specific_data = Some(psd),
            Err(message) => return json_error(StatusCode::BAD_REQUEST, message),
        }
    }
    let provider = busbar_providers::registry::resolve_alias(request.provider.trim());
    if provider.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Provider and API key required");
    }
    let psd = request.provider_specific_data.unwrap_or_default();

    // Custom provider nodes (OpenAI-compatible, Anthropic-compatible, custom embedding).
    if let Ok(Some(node)) = state.repo.get_provider_node_by_id(provider) {
        let data = node.data.as_object().cloned().unwrap_or_default();
        let base_url = data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if data.get("apiType").and_then(Value::as_str) == Some(busbar_policy::customjson::API_TYPE) {
            let custom_json = data.get("customJson").cloned().unwrap_or(Value::Null);
            let result = super::probe::probe_custom_json_configuration(
                &state.http,
                base_url.trim(),
                &custom_json,
                &request.api_key,
                request.model_id.trim(),
                request.validate_only,
            )
            .await;
            return Json(match result {
                Ok(()) => json!({"valid":true,"supported":true,"error":Value::Null}),
                Err(message) => json!({"valid":false,"supported":true,"error":message}),
            })
            .into_response();
        }
        return Json(
            vendor_validate::validate_node_connection(
                &state.http,
                &node.id,
                node.r#type.as_deref().unwrap_or_default(),
                base_url,
                &request.api_key,
                &psd,
            )
            .await,
        )
        .into_response();
    }

    let config = busbar_providers::registry::get(provider);
    // ollama-local needs no key; noAuth providers are valid without one.
    if request.api_key.is_empty()
        && provider != "ollama-local"
        && !config.is_some_and(|config| config.no_auth)
    {
        return json_error(StatusCode::BAD_REQUEST, "Provider and API key required");
    }
    let Some(config) = config else {
        return json_error(StatusCode::BAD_REQUEST, "Provider validation not supported");
    };
    let outcome = vendor_validate::validate_provider_key(
        &state,
        &state.http,
        provider,
        config,
        &request.api_key,
        &psd,
    )
    .await;
    if !outcome.supported {
        return json_error(StatusCode::BAD_REQUEST, "Provider validation not supported");
    }
    let error = if outcome.valid {
        Value::Null
    } else if outcome.message.is_empty() {
        json!("Invalid API key")
    } else {
        json!(outcome.message)
    };
    Json(json!({"valid":outcome.valid,"supported":true,"error":error})).into_response()
}
