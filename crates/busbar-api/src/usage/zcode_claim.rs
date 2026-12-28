//! ZCode plan claims: list claimable plans and claim one (Go `usage_zcode_claim.go`).

use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex},
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};

use super::{
    live,
    quota::{RUNTIME, UsageRuntime},
    reset_credits::{PROVIDER_FAILED, plain_error, read_body},
};
use crate::{ApiState, media::error_json::json_error};

/// Claiming consumes a one-time campaign grant, so one claim per connection runs at a time.
static IN_FLIGHT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

struct InFlight(String);

impl InFlight {
    fn acquire(id: &str) -> Option<Self> {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned())
            .then(|| Self(id.to_owned()))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route(
        "/api/usage/{connection_id}/zcode-claim",
        get(list_route).post(claim_route),
    )
}

async fn list_route(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    list_claimable(&state, &RUNTIME, &id).await
}

async fn claim_route(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: Request<Body>,
) -> Response {
    let body = read_body(request).await;
    claim(&state, &RUNTIME, &id, body.as_deref()).await
}

/// The plan JWT and stored device id of a ZCode connection, or the response that refuses it.
fn resolve(state: &ApiState, id: &str) -> Result<(String, String), Response> {
    let connection = match state.repo.get_provider_connection_by_id(id) {
        Ok(Some(connection)) => connection,
        Ok(None) => return Err(json_error(StatusCode::NOT_FOUND, "connection not found")),
        Err(error) => {
            return Err(json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                error.to_string(),
            ));
        }
    };
    if connection.provider != "zcode" {
        return Err(plain_error(
            StatusCode::BAD_REQUEST,
            "Plan claims are only available for ZCode connections.",
        ));
    }
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let (access_token, api_key, psd) = live::usage_creds(&data);
    let jwt = live::first_non_empty(&[&access_token, &api_key]).to_owned();
    if jwt.is_empty() {
        return Err(plain_error(
            StatusCode::BAD_REQUEST,
            "ZCode plan token is missing. Re-authorize the connection.",
        ));
    }
    Ok((jwt, live::psd_str(&psd, &["deviceId"])))
}

pub(super) async fn list_claimable(state: &ApiState, runtime: &UsageRuntime, id: &str) -> Response {
    let (jwt, device_id) = match resolve(state, id) {
        Ok(found) => found,
        Err(response) => return response,
    };
    match live::claimable_plans(&state.http, &runtime.endpoints.zcode, &jwt, &device_id).await {
        Ok(plans) => Json(json!({"connectionId": id, "plans": plans})).into_response(),
        Err(error) => plain_error(PROVIDER_FAILED, &error.message),
    }
}

pub(super) async fn claim(
    state: &ApiState,
    runtime: &UsageRuntime,
    id: &str,
    raw: Option<&[u8]>,
) -> Response {
    let (jwt, device_id) = match resolve(state, id) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let Some(raw) = raw else {
        return plain_error(StatusCode::BAD_REQUEST, "failed to read request body");
    };
    let body: Value = if raw.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(raw) {
            Ok(body) => body,
            Err(_) => return plain_error(StatusCode::BAD_REQUEST, "invalid JSON body"),
        }
    };
    let plan_id = body
        .get("planId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if plan_id.is_empty() {
        return plain_error(StatusCode::BAD_REQUEST, "planId is required");
    }
    let Some(_guard) = InFlight::acquire(id) else {
        return json_error(
            StatusCode::CONFLICT,
            "A ZCode plan claim is already in progress for this connection.",
        );
    };
    let (result, status, outcome) = live::claim_plan(
        &state.http,
        &runtime.endpoints.zcode,
        &jwt,
        &device_id,
        &plan_id,
    )
    .await;
    match outcome {
        Ok(()) => Json(result).into_response(),
        Err(_) if status == 401 || status == 403 => plain_error(
            StatusCode::UNAUTHORIZED,
            "ZCode authentication expired. Please re-authorize this connection.",
        ),
        Err(error) => {
            // The claim may or may not have landed: report the server's own message and code.
            let message = if result.message.is_empty() {
                error
            } else {
                result.message.clone()
            };
            (PROVIDER_FAILED, Json(json!({"claimed": false, "planId": plan_id, "code": result.code, "message": message}))).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::usage::test_support::{body_json, seed, state};

    // go: internal/handlers/dashboard/usage_zcode_claim_test.go::TestHandleZcodeClaimRejectsOtherProviders
    #[tokio::test]
    async fn claim_rejects_other_providers() {
        let (_dir, state) = state();
        seed(
            &state,
            "conn-glm-not-zcode",
            "glm",
            "api_key",
            &json!({"apiKey": "k"}),
        );
        let (status, body) = body_json(
            claim(
                &state,
                &UsageRuntime::default(),
                "conn-glm-not-zcode",
                Some(br#"{"planId":"p"}"#),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body.to_string().contains("ZCode"),
            "body should carry the ZCode-only message: {body}"
        );
    }
}
