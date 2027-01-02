//! Codex and Claude reset credits (Go `usage_codex_reset.go`, `usage_claude_reset.go`).

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use busbar_chat::codexquota::{self, Error as CodexError};
use serde_json::{Value, json};

use super::{
    live::{self, usage_do},
    quota::{RUNTIME, UsageRuntime},
};
use crate::{ApiState, media::error_json::json_error};

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/usage/{connection_id}/reset-credits",
            get(list_codex_route),
        )
        .route(
            "/api/usage/{connection_id}/reset-credits/consume",
            post(consume_codex_route),
        )
        .route(
            "/api/usage/{connection_id}/claude-reset-credits",
            get(list_claude_route),
        )
        .route(
            "/api/usage/{connection_id}/claude-reset-credits/consume",
            post(consume_claude_route),
        )
}

async fn list_codex_route(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    list_codex(&state, &RUNTIME, &id).await
}

async fn consume_codex_route(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: Request<Body>,
) -> Response {
    let body = read_body(request).await;
    consume_codex(&state, &RUNTIME, &id, body.as_deref()).await
}

async fn list_claude_route(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    list_claude(&state, &RUNTIME, &id).await
}

async fn consume_claude_route(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: Request<Body>,
) -> Response {
    let body = read_body(request).await;
    consume_claude(&state, &RUNTIME, &id, body.as_deref()).await
}

/// The provider refused or could not be reached. Not a 502: Cloudflare swaps the body of a 502 or
/// 504 for its own page, and the reason never reaches the dashboard.
pub(super) const PROVIDER_FAILED: StatusCode = StatusCode::FAILED_DEPENDENCY;

/// At most 8 KiB; `None` when the body could not be read.
pub(super) async fn read_body(request: Request<Body>) -> Option<Vec<u8>> {
    let bytes = axum::body::to_bytes(request.into_body(), 8 * 1024)
        .await
        .ok()?;
    Some(bytes.to_vec())
}

/// Next's flat `{ error: "message" }` shape.
pub(super) fn plain_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

/// A 401 is never passed through: the dashboard client treats any 401 as an expired session and
/// logs the user out, and an upstream rejecting its own token is not that.
fn reset_credit_error(error: &CodexError) -> Response {
    let mut status = PROVIDER_FAILED;
    let mut payload = json!({"outcome": "error"});
    if let CodexError::Reset(typed) = error {
        status = StatusCode::from_u16(typed.status).unwrap_or(PROVIDER_FAILED);
        if status.is_server_error() || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            status = PROVIDER_FAILED;
        }
        payload["error"] = json!(typed.message);
        payload["code"] = json!(typed.code);
    } else {
        payload["error"] = json!(error.to_string());
    }
    (status, Json(payload)).into_response()
}

fn untyped_error(message: String) -> Response {
    (
        PROVIDER_FAILED,
        Json(json!({"outcome": "error", "error": message})),
    )
        .into_response()
}

/// A key the client supplies is reused so a retried click cannot redeem twice.
fn idempotency_key(body: &Value) -> String {
    match body.get("idempotencyKey").and_then(Value::as_str) {
        Some(key) if !key.is_empty() => key.to_owned(),
        _ => format!("reset-{}", uuid::Uuid::new_v4().simple()),
    }
}

fn text(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn parse_body(raw: Option<&[u8]>) -> Value {
    raw.and_then(|bytes| serde_json::from_slice(bytes).ok())
        .unwrap_or(Value::Null)
}

fn psd_text(data: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            data.pointer(&format!("/providerSpecificData/{key}"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_default()
        .to_owned()
}

fn credential(data: &Value) -> String {
    let token = data
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if token.is_empty() {
        data.get("apiKey")
            .and_then(Value::as_str)
            .unwrap_or_default()
    } else {
        token
    }
    .to_owned()
}

struct Target {
    connection_id: String,
    access_token: String,
    account_id: String,
    data: Value,
}

/// Loads the connection behind a request and refuses what these routes cannot serve.
fn resolve(
    state: &ApiState,
    id: &str,
    provider: &str,
    refusal: &str,
    token_missing: &str,
    oauth_only: bool,
) -> Result<Target, Response> {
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
    if !super::quota::switched_on(&connection) {
        return Err(plain_error(
            StatusCode::BAD_REQUEST,
            "Connection is turned off.",
        ));
    }
    if connection.provider != provider {
        return Err(plain_error(StatusCode::BAD_REQUEST, refusal));
    }
    if oauth_only && connection.auth_type != "oauth" {
        return Err(plain_error(
            StatusCode::BAD_REQUEST,
            "Codex reset credits require an OAuth connection.",
        ));
    }
    let data = serde_json::from_str::<Value>(&connection.data).unwrap_or(Value::Null);
    let access_token = credential(&data);
    if access_token.is_empty() {
        return Err(plain_error(StatusCode::UNAUTHORIZED, token_missing));
    }
    let account_id = psd_text(&data, &["chatgptAccountId", "chatgpt_account_id"]);
    Ok(Target {
        connection_id: connection.id,
        access_token,
        account_id,
        data,
    })
}

async fn acquire_slot(runtime: &UsageRuntime) -> Result<(), Response> {
    runtime
        .gate
        .acquire(None)
        .await
        .map_err(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "quota fetch gate closed"))
}

fn resolve_codex(state: &ApiState, id: &str) -> Result<Target, Response> {
    resolve(
        state,
        id,
        "codex",
        "Reset credits can only be redeemed for OpenAI Codex accounts.",
        "Codex OAuth access token is missing.",
        true,
    )
}

pub(super) async fn list_codex(state: &ApiState, runtime: &UsageRuntime, id: &str) -> Response {
    let target = match resolve_codex(state, id) {
        Ok(target) => target,
        Err(response) => return response,
    };
    if let Err(response) = acquire_slot(runtime).await {
        return response;
    }
    let list = match codexquota::list_reset_credits(
        &state.http,
        &runtime.endpoints.codex,
        &target.access_token,
        &target.account_id,
        None,
        Utc::now(),
    )
    .await
    {
        Ok(list) => list,
        Err(error) => return reset_credit_error(&error),
    };
    let credits: Vec<Value> = list
        .credits
        .iter()
        .map(|credit| {
            json!({
                "selectionToken": credit.id,
                "resetType": credit.reset_type,
                "status": credit.status,
                "grantedAt": credit.granted_at,
                "expiresAt": credit.expires_at,
                "title": credit.title,
                "description": credit.desc,
            })
        })
        .collect();
    Json(json!({"credits": credits, "availableCount": list.available_count})).into_response()
}

pub(super) async fn consume_codex(
    state: &ApiState,
    runtime: &UsageRuntime,
    id: &str,
    raw: Option<&[u8]>,
) -> Response {
    let target = match resolve_codex(state, id) {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(raw) = raw else {
        return plain_error(StatusCode::BAD_REQUEST, "failed to read request body");
    };
    let body = parse_body(Some(raw));
    let key = idempotency_key(&body);
    if let Err(response) = acquire_slot(runtime).await {
        return response;
    }
    let (outcome, credit) = match codexquota::consume_reset_credit(
        &state.http,
        &runtime.endpoints.codex,
        &target.access_token,
        &target.account_id,
        &key,
        &text(&body, "selectionToken"),
        None,
        Utc::now(),
    )
    .await
    {
        Ok(done) => done,
        Err(error) => return reset_credit_error(&error),
    };
    busbar_chat::codex_quota_block::clear_codex_quota_block(&target.connection_id);
    if let Err(error) = state
        .repo
        .reset_connection_health_state(&target.connection_id)
    {
        tracing::warn!(conn_id = %target.connection_id, %error, "failed to reset connection health state");
    }
    Json(json!({"outcome": outcome, "selectionToken": credit.id, "idempotencyKey": key}))
        .into_response()
}

/// Claude target plus the Anthropic organization UUID, looked up (and remembered) when unset.
async fn resolve_claude(
    state: &ApiState,
    runtime: &UsageRuntime,
    id: &str,
) -> Result<(Target, String), Response> {
    let target = resolve(
        state,
        id,
        "claude",
        "Reset credits can only be redeemed for Anthropic Claude connections.",
        "Claude OAuth access token is missing.",
        false,
    )?;
    let mut org = psd_text(&target.data, &["organizationUuid", "org_uuid"]);
    if org.is_empty()
        && let Some(found) = fetch_org_uuid(state, runtime, &target.access_token)
            .await
            .filter(|org| !org.is_empty())
    {
        // Best effort: the lookup is repeated next time if the write fails. The row may have
        // been refreshed during the lookup, so only this field is written.
        let _lock = busbar_chat::service::lock_oauth_connection(&target.connection_id).await;
        let _ = state.repo.edit_connection_data(&target.connection_id, |data| {
            let psd = data
                .entry("providerSpecificData")
                .or_insert(Value::Null);
            if !psd.is_object() {
                *psd = json!({});
            }
            psd["organizationUuid"] = json!(found);
            true
        });
        org = found;
    }
    Ok((target, org))
}

async fn fetch_org_uuid(state: &ApiState, runtime: &UsageRuntime, token: &str) -> Option<String> {
    let reply = usage_do(
        &state.http,
        reqwest::Method::GET,
        &runtime.endpoints.claude.profile,
        &live::claude_headers(token),
        None,
    )
    .await
    .ok()?;
    if reply.status != 200 {
        return None;
    }
    let body: Value = serde_json::from_slice(&reply.body).ok()?;
    body.pointer("/organization/uuid")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

pub(super) async fn list_claude(state: &ApiState, runtime: &UsageRuntime, id: &str) -> Response {
    let (target, _) = match resolve_claude(state, runtime, id).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if let Err(response) = acquire_slot(runtime).await {
        return response;
    }
    let usage_url = &runtime.endpoints.claude.usage;
    let url = format!(
        "{usage_url}{}cedar_ember=1&skip_spend=1",
        if usage_url.contains('?') { "&" } else { "?" }
    );
    let reply = match usage_do(
        &state.http,
        reqwest::Method::GET,
        &url,
        &live::claude_headers(&target.access_token),
        None,
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => {
            return untyped_error(format!("failed to fetch Claude reset credits: {error}"));
        }
    };
    if reply.status != 200 {
        return untyped_error(match reply.status {
            429 => "Claude is limiting usage checks right now. Try again in a few minutes.".into(),
            401 | 403 => "Claude refused this login. Refresh the quota, and sign in again if this stays.".into(),
            status => format!("Claude could not list the resets (status {status}). Try again shortly."),
        });
    }
    let usage: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    let Some(ember) = usage.get("cedar_ember").and_then(Value::as_object) else {
        return Json(json!({"credits": [], "availableCount": 0})).into_response();
    };
    let mut credits = Vec::new();
    let mut available = 0_i64;
    for grant in ember
        .get("grants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|grant| grant.is_object())
    {
        let field = |key: &str| grant.get(key).and_then(Value::as_str).unwrap_or_default();
        let resets_left = grant
            .get("resets_left")
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as i64;
        if resets_left > 0 && grant.get("usable_now").and_then(Value::as_bool) == Some(true) {
            available += resets_left;
        }
        let clears: Vec<&str> = grant
            .get("clears")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().unwrap_or_default())
                    .collect()
            })
            .unwrap_or_default();
        credits.push(json!({
            "selectionToken": field("id"),
            "resetType": field("type"),
            "status": "available",
            "grantedAt": field("starts_at"),
            "expiresAt": field("ends_at"),
            "title": field("label"),
            "description": if clears.is_empty() { String::new() } else { format!("Clears: {}", clears.join(", ")) },
        }));
    }
    Json(json!({"credits": credits, "availableCount": available})).into_response()
}

pub(super) async fn consume_claude(
    state: &ApiState,
    runtime: &UsageRuntime,
    id: &str,
    raw: Option<&[u8]>,
) -> Response {
    let (target, org) = match resolve_claude(state, runtime, id).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let Some(raw) = raw else {
        return plain_error(StatusCode::BAD_REQUEST, "failed to read request body");
    };
    let body = parse_body(Some(raw));
    let selection = text(&body, "selectionToken");
    if selection.is_empty() {
        return plain_error(StatusCode::BAD_REQUEST, "missing selectionToken (grant_id)");
    }
    let key = idempotency_key(&body);
    if org.is_empty() {
        return plain_error(
            PROVIDER_FAILED,
            "failed to resolve Anthropic organization UUID for connection",
        );
    }
    if let Err(response) = acquire_slot(runtime).await {
        return response;
    }
    let url = format!(
        "{}/api/organizations/{org}/reset_rate_limits",
        runtime.endpoints.claude_reset_claim
    );
    let payload = json!({"program": "cedar_ember", "grant_id": selection, "request_id": key})
        .to_string()
        .into_bytes();
    let mut headers = live::claude_headers(&target.access_token);
    headers.push(("Content-Type", "application/json".into()));
    let reply = match usage_do(
        &state.http,
        reqwest::Method::POST,
        &url,
        &headers,
        Some(payload),
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => {
            return untyped_error(format!(
                "redeem Claude reset credit request failed: {error}"
            ));
        }
    };
    if !(200..300).contains(&reply.status) {
        let parsed: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
        let message = [parsed.pointer("/error/message"), parsed.get("message")]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|message| !message.is_empty())
            .map_or_else(
                || String::from_utf8_lossy(&reply.body).into_owned(),
                str::to_owned,
            );
        return untyped_error(format!(
            "anthropic rejected reset credit redemption ({}): {message}",
            reply.status
        ));
    }
    if let Err(error) = state
        .repo
        .reset_connection_health_state(&target.connection_id)
    {
        tracing::warn!(conn_id = %target.connection_id, %error, "failed to reset connection health state");
    }
    live::forget_claude_usage_window(&target.access_token);
    Json(json!({"outcome": "reset", "selectionToken": selection, "idempotencyKey": key}))
        .into_response()
}
