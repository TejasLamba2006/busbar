//! GLM (international) reset cards: list and redeem (Go `usage_glm_reset.go`).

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
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::{
    live::{self, usage_do},
    quota::{RUNTIME, UsageRuntime},
    reset_credits::{PROVIDER_FAILED, plain_error, read_body},
};
use crate::{ApiState, media::error_json::json_error};

/// Connections with a redemption in flight: a second click must not spend a second card.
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
        "/api/usage/{connection_id}/glm-reset-cards",
        get(list_route).post(redeem_route),
    )
}

async fn list_route(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    list_cards(&state, &RUNTIME, &id).await
}

async fn redeem_route(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: Request<Body>,
) -> Response {
    let body = read_body(request).await;
    redeem_card(&state, &RUNTIME, &id, body.as_deref()).await
}

/// The key or token of a GLM connection, or the response that refuses it.
fn resolve(state: &ApiState, id: &str, refusal: &str) -> Result<String, Response> {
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
    if connection.provider != "glm" {
        return Err(plain_error(StatusCode::BAD_REQUEST, refusal));
    }
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let (access_token, api_key, _) = live::usage_creds(&data);
    let token = live::first_non_empty(&[&api_key, &access_token]).to_owned();
    if token.is_empty() {
        return Err(plain_error(
            StatusCode::BAD_REQUEST,
            "GLM API key or access token is missing.",
        ));
    }
    Ok(token)
}

fn cards_error(message: &str) -> Response {
    if message.contains("unauthorized") || message.contains("401") {
        return plain_error(
            StatusCode::UNAUTHORIZED,
            "GLM token expired. Re-authenticate the connection to refresh reset cards.",
        );
    }
    plain_error(PROVIDER_FAILED, message)
}

pub(super) async fn list_cards(state: &ApiState, runtime: &UsageRuntime, id: &str) -> Response {
    let token = match resolve(
        state,
        id,
        "Reset cards are only available for GLM (international) connections.",
    ) {
        Ok(token) => token,
        Err(response) => return response,
    };
    match live::fetch_glm_reset_cards(&state.http, &runtime.endpoints.glm.reset_list, &token).await
    {
        Ok(cards) => Json(cards).into_response(),
        Err(message) => cards_error(&message),
    }
}

fn uncertain(already_used: bool) -> Response {
    // Never forward an upstream 401: the dashboard client reads any 401 as an expired session.
    (
        PROVIDER_FAILED,
        Json(json!({
            "reset": false,
            "alreadyUsed": already_used,
            "uncertain": true,
            "code": "uncertain",
            "message": "Reset outcome is unknown. Check the Z.ai dashboard before trying again.",
        })),
    )
        .into_response()
}

pub(super) async fn redeem_card(
    state: &ApiState,
    runtime: &UsageRuntime,
    id: &str,
    raw: Option<&[u8]>,
) -> Response {
    let token = match resolve(
        state,
        id,
        "Reset cards can only be redeemed for GLM (international) connections.",
    ) {
        Ok(token) => token,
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
    let field = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let (record_id, card_type) = (field("recordId"), field("type"));
    if record_id.is_empty() {
        return plain_error(StatusCode::BAD_REQUEST, "recordId is required");
    }
    if card_type.is_empty() {
        return plain_error(StatusCode::BAD_REQUEST, "type is required");
    }
    if card_type != "FIVE_HOUR" && card_type != "WEEK" {
        return plain_error(StatusCode::BAD_REQUEST, "type must be FIVE_HOUR or WEEK");
    }
    let Some(_guard) = InFlight::acquire(id) else {
        return json_error(
            StatusCode::CONFLICT,
            "A reset-card redemption is already in progress for this connection.",
        );
    };
    // Re-read the inventory to be sure the card still exists and has not expired.
    let inventory =
        match live::fetch_glm_reset_cards(&state.http, &runtime.endpoints.glm.reset_list, &token)
            .await
        {
            Ok(inventory) => inventory,
            Err(message) => return cards_error(&message),
        };
    let selected = inventory["cards"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|card| card["recordId"] == record_id.as_str() && card["type"] == card_type.as_str());
    let Some(selected) = selected else {
        return json_error(
            StatusCode::CONFLICT,
            "Selected reset card is no longer available.",
        );
    };
    let expired = selected["expiresAt"]
        .as_str()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .is_some_and(|at| Utc::now() > at);
    if expired {
        return json_error(StatusCode::CONFLICT, "Selected reset card has expired.");
    }

    let request_id = uuid::Uuid::new_v4().to_string();
    let payload = json!({"targetType": "PERSONAL", "resetType": card_type, "recordId": record_id, "requestId": request_id}).to_string().into_bytes();
    let headers = [
        ("Authorization", format!("Bearer {}", token.trim())),
        ("Accept", "application/json".to_owned()),
        ("Content-Type", "application/json".to_owned()),
    ];
    let Ok(reply) = usage_do(
        &state.http,
        reqwest::Method::POST,
        &runtime.endpoints.glm.reset_use,
        &headers,
        Some(payload),
    )
    .await
    else {
        return uncertain(false);
    };
    let answer: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    let already_used = answer.get("alreadyUsed").and_then(Value::as_bool) == Some(true);
    let code_ok = match answer.get("code") {
        Some(Value::Number(code)) => matches!(code.as_f64(), Some(c) if c == 0.0 || c == 200.0),
        Some(Value::String(code)) => code == "0" || code == "200",
        _ => false,
    };
    let success = reply.status == 200
        && answer.get("success").and_then(Value::as_bool) == Some(true)
        && !already_used
        && code_ok;
    if !success {
        return uncertain(already_used);
    }
    Json(json!({
        "reset": true,
        "alreadyUsed": false,
        "uncertain": false,
        "code": "SUCCESS",
        "message": "GLM usage reset successfully.",
        "recordId": record_id,
        "type": card_type,
        "requestId": request_id,
    }))
    .into_response()
}

#[cfg(test)]
mod tests;
