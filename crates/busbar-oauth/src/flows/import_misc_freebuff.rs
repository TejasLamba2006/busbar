use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use base64::Engine;
use busbar_api::ApiState;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::Digest;
use uuid::Uuid;

use super::{connection_id, error, save};

#[cfg(test)]
#[path = "oauth_ports_freebuff_tests.rs"]
mod oauth_ports_tests;

const AUTH_BASE: &str = "https://freebuff.com";
const API_BASE: &str = "https://www.codebuff.com";
const USER_AGENT: &str = "Freebuff-CLI/0.2.36";
static PENDING: LazyLock<Mutex<HashMap<String, i64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Go `freebuffAuthBaseURL` (login and status) and `freebuffAPIBaseURL` (session); tests point
/// both at a loopback upstream.
#[derive(Clone)]
struct Bases {
    auth: String,
    api: String,
}

#[derive(Clone)]
struct Ctx {
    state: ApiState,
    bases: Bases,
}

pub(super) fn routes(state: ApiState) -> Router {
    routes_at(
        state,
        Bases {
            auth: AUTH_BASE.to_owned(),
            api: API_BASE.to_owned(),
        },
    )
}

fn routes_at(state: ApiState, bases: Bases) -> Router {
    Router::new()
        .route("/api/oauth/freebuff/initiate", post(initiate))
        .route("/api/oauth/freebuff/poll", post(poll))
        .route("/api/oauth/freebuff/session", get(session))
        .route("/api/oauth/freebuff/session/switch", post(session_switch))
        .with_state(Ctx { state, bases })
}

async fn initiate(State(ctx): State<Ctx>) -> axum::response::Response {
    use rand::RngCore;
    let (state, auth_base) = (&ctx.state, ctx.bases.auth.as_str());
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    let mut auth_code = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let mut fingerprint_hash = hex::encode(sha2::Sha256::digest(auth_code.as_bytes()));
    let mut fingerprint_id = Uuid::new_v4().to_string();
    let mut expires_at = now_ms() + 3_600_000;
    let mut login_url = format!("{auth_base}/login?auth_code={auth_code}");
    // Register the code upstream; a failed registration keeps the locally minted values.
    if let Ok(response) = state
        .http
        .post(format!("{auth_base}/api/auth/cli/code"))
        .header("User-Agent", USER_AGENT)
        .json(&json!({"fingerprintId":fingerprint_id,"fingerprintHash":fingerprint_hash}))
        .send()
        .await
        && response.status() == StatusCode::OK
        && let Ok(bytes) = response.bytes().await
        && let Ok(result) = serde_json::from_slice::<Value>(&bytes[..bytes.len().min(1 << 20)])
    {
        let text = |key: &str| {
            result
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        };
        if let Some(value) = text("fingerprintId") {
            fingerprint_id = value.to_owned();
        }
        if let Some(value) = text("fingerprintHash") {
            fingerprint_hash = value.to_owned();
        }
        if let Some(value) = text("loginUrl") {
            login_url = value.to_owned();
            if let Some((_, code)) = value.split_once("auth_code=") {
                auth_code = code.split("auth_code=").next().unwrap_or(code).to_owned();
            }
        }
        if let Some(value) = result
            .get("expiresAt")
            .and_then(Value::as_i64)
            .filter(|value| *value > 0)
        {
            expires_at = value;
        }
    }
    if let Ok(mut pending) = PENDING.lock() {
        pending.insert(fingerprint_id.clone(), expires_at);
    }
    Json(json!({"loginUrl":login_url,"authCode":auth_code,"fingerprintId":fingerprint_id,"fingerprintHash":fingerprint_hash,"expiresAt":expires_at})).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PollRequest {
    fingerprint_id: Option<String>,
    fingerprint_hash: Option<String>,
    expires_at: Option<Value>,
    #[serde(rename = "fingerprint_id")]
    fingerprint_id_snake: Option<String>,
    #[serde(rename = "fingerprint_hash")]
    fingerprint_hash_snake: Option<String>,
}

/// Go `io.LimitReader(r.Body, max)`: stops pulling the body once `max` bytes are in hand.
async fn read_capped(body: axum::body::Body, max: usize) -> Vec<u8> {
    use futures_util::StreamExt;
    let mut stream = body.into_data_stream();
    let mut out = Vec::new();
    while out.len() < max {
        match stream.next().await {
            Some(Ok(chunk)) => out.extend_from_slice(&chunk),
            _ => break,
        }
    }
    out.truncate(max);
    out
}

async fn poll(State(ctx): State<Ctx>, body: axum::body::Body) -> axum::response::Response {
    let (state, auth_base) = (&ctx.state, ctx.bases.auth.as_str());
    let body = read_capped(body, 1 << 20).await;
    let Ok(request) = serde_json::from_slice::<PollRequest>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let id = request
        .fingerprint_id
        .filter(|s| !s.is_empty())
        .or(request.fingerprint_id_snake)
        .unwrap_or_default();
    let hash = request
        .fingerprint_hash
        .filter(|s| !s.is_empty())
        .or(request.fingerprint_hash_snake)
        .unwrap_or_default();
    if id.is_empty() || hash.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "missing fingerprintId or fingerprintHash",
        );
    }
    let now = now_ms();
    let expiry = PENDING
        .lock()
        .ok()
        .and_then(|mut pending| {
            pending.retain(|_, deadline| *deadline > now);
            pending.get(&id).copied()
        })
        .or_else(|| request.expires_at.as_ref().and_then(parse_millis))
        .unwrap_or(now + 3_600_000);
    let response = match state
        .http
        .get(format!("{auth_base}/api/auth/cli/status"))
        .header("User-Agent", USER_AGENT)
        .query(&[
            ("fingerprintId", &id),
            ("fingerprintHash", &hash),
            ("expiresAt", &expiry.to_string()),
        ])
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return super::error(
                StatusCode::BAD_GATEWAY,
                format!("freebuff status failed: {error}"),
            );
        }
    };
    let status = response.status();
    let bytes = match response.bytes().await {
        Ok(bytes) => bytes,
        Err(_) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "failed to read freebuff status response",
            );
        }
    };
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::NO_CONTENT || bytes.is_empty() {
        return Json(json!({"status":"pending"})).into_response();
    }
    if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
        if let Ok(mut pending) = PENDING.lock() {
            pending.remove(&id);
        }
        return Json(json!({"status":"expired"})).into_response();
    }
    let Ok(result) = serde_json::from_slice::<Value>(&bytes) else {
        if status != StatusCode::OK {
            return Json(json!({"status":"pending"})).into_response();
        }
        return error(
            StatusCode::BAD_GATEWAY,
            "failed to parse freebuff status response",
        );
    };
    let user = result.get("user").unwrap_or(&Value::Null);
    let token = [
        "authToken",
        "auth_token",
        "accessToken",
        "token",
        "access_token",
        "apiKey",
    ]
    .iter()
    .find_map(|key| {
        result
            .get(key)
            .and_then(Value::as_str)
            .or_else(|| user.get(key).and_then(Value::as_str))
    })
    .unwrap_or_default();
    let mut flow_status = result
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if flow_status == "success" || flow_status == "ok" {
        flow_status = "authorized".into();
    }
    if flow_status.is_empty() {
        let mentions_expired = ["error", "message"].iter().any(|key| {
            result
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|text| text.to_lowercase().contains("expired"))
        });
        flow_status = if !token.is_empty() || user.is_object() {
            "authorized".into()
        } else if mentions_expired {
            "expired".into()
        } else {
            "pending".into()
        };
    }
    if flow_status == "pending" {
        return Json(json!({"status":"pending"})).into_response();
    }
    if flow_status == "expired" {
        if let Ok(mut pending) = PENDING.lock() {
            pending.remove(&id);
        }
        return Json(json!({"status":"expired"})).into_response();
    }
    if token.is_empty() {
        return Json(json!({"status":"pending"})).into_response();
    }
    if let Ok(mut pending) = PENDING.lock() {
        pending.remove(&id);
    }
    let email = result
        .get("email")
        .or_else(|| user.get("email"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let name = result
        .get("name")
        .or_else(|| user.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let user_id = result
        .get("userId")
        .or_else(|| result.get("user_id"))
        .or_else(|| user.get("id"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let conn_id = connection_id("fb", token);
    // Go `connectionDisplayName`: the account email, else its name, else the connection id.
    let display = if !email.is_empty() {
        email
    } else if !name.trim().is_empty() {
        name
    } else {
        conn_id.as_str()
    };
    let mut data = Map::from_iter([
        ("authToken".into(), json!(token)),
        ("apiKey".into(), json!(token)),
        ("accessToken".into(), json!(token)),
        (
            "providerSpecificData".into(),
            json!({"authMethod":"device_code","fingerprintId":id}),
        ),
    ]);
    for (key, value) in [("email", email), ("name", name), ("userId", user_id)] {
        if !value.is_empty() {
            data.insert(key.into(), json!(value));
        }
    }
    let stored = match state.repo.get_provider_connection_by_id(&conn_id) {
        Ok(Some(_)) => state
            .repo
            .replace_provider_connection_payload(
                &conn_id,
                display,
                &serde_json::to_string(&data).unwrap_or_default(),
            )
            .map_err(|error| error.to_string()),
        _ => save(state, &conn_id, "freebuff", display, &data),
    };
    if let Err(message) = stored {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save connection: {message}"),
        );
    }
    Json(json!({"status":"authorized","connectionId":conn_id})).into_response()
}

async fn session(
    State(ctx): State<Ctx>,
    Query(query): Query<HashMap<String, String>>,
) -> axum::response::Response {
    let (state, api_base) = (&ctx.state, ctx.bases.api.as_str());
    let conn = if let Some(id) = query.get("connectionId").filter(|id| !id.is_empty()) {
        state.repo.get_provider_connection_by_id(id).ok().flatten()
    } else {
        state
            .repo
            .get_provider_connections_in_scope("freebuff", true, None)
            .ok()
            .and_then(|mut values| {
                if values.is_empty() {
                    None
                } else {
                    Some(values.remove(0))
                }
            })
    };
    let Some(conn) = conn else {
        return Json(json!({"status":"none"})).into_response();
    };
    let token = connection_token(&conn.data);
    if token.is_empty() {
        return Json(json!({"connectionId":conn.id,"connectionName":conn.name,"status":"none"}))
            .into_response();
    }
    let response = match state
        .http
        .get(format!("{api_base}/api/v1/freebuff/session"))
        .bearer_auth(&token)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(response) => response,
        Err(err) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("freebuff session request failed: {err}"),
            );
        }
    };
    // A refused credential is not one condition: `banned` and `country_blocked` come back as
    // 403 bodies and mean "add another account", not "log in again".
    if response.status() == StatusCode::UNAUTHORIZED || response.status() == StatusCode::FORBIDDEN {
        let refusal = response.bytes().await.unwrap_or_default();
        let refusal = &refusal[..refusal.len().min(64 * 1024)];
        let refused = serde_json::from_slice::<Value>(refusal.trim_ascii())
            .ok()
            .and_then(|body| body.get("status").and_then(Value::as_str).map(str::to_owned))
            .map(|status| status.trim().to_lowercase());
        let refused = match refused.as_deref() {
            Some("banned") => "banned",
            Some("country_blocked") => "country_blocked",
            _ => "unauthorized",
        };
        update_connection_freebuff_model(state, &conn.id, "");
        return Json(json!({"connectionId":conn.id,"connectionName":conn.name,"status":refused}))
            .into_response();
    }
    if response.status() == StatusCode::NOT_FOUND {
        return Json(json!({"connectionId":conn.id,"connectionName":conn.name,"status":"none"}))
            .into_response();
    }
    let http_status = response.status();
    let Ok(bytes) = response.bytes().await else {
        return error(
            StatusCode::BAD_GATEWAY,
            "failed to read freebuff session response",
        );
    };
    if http_status != StatusCode::OK {
        return Json(json!({"connectionId":conn.id,"connectionName":conn.name,"status":"none"}))
            .into_response();
    }
    let Ok(result) = serde_json::from_slice::<Value>(&bytes[..bytes.len().min(1 << 20)]) else {
        return error(
            StatusCode::BAD_GATEWAY,
            "failed to parse freebuff session response",
        );
    };
    let model = result
        .get("currentModel")
        .or_else(|| result.get("model"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut status = result
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if status.is_empty() {
        status = if model.is_empty() {
            "none".into()
        } else {
            "active".into()
        };
    }
    if ![
        "active",
        "queued",
        "ended",
        "unauthorized",
        "banned",
        "country_blocked",
    ]
    .contains(&status.as_str())
    {
        status = "none".into();
    }
    let text = |key: &str| {
        result
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    };
    let mut out = json!({"status":status,"connectionId":conn.id,"connectionName":conn.name});
    // The seat's identity only means something while one is held: an ended session keeps its
    // last model upstream, and echoing it would name a model the account is no longer on.
    if ["active", "queued"].contains(&status.as_str()) {
        if !model.is_empty() {
            out["currentModel"] = json!(model);
        }
        for key in ["instanceId", "expiresAt"] {
            if let Some(value) = text(key) {
                out[key] = json!(value);
            }
        }
    }
    if let Some(freebucks) = result.get("freebucks").filter(|value| value.is_object()) {
        out["freebucks"] = freebucks.clone();
    }
    for key in ["accessTier", "countryCode", "countryBlockReason"] {
        if let Some(value) = text(key) {
            out[key] = json!(value);
        }
    }
    if let Some(limit) = result
        .pointer("/rateLimit/limit")
        .and_then(Value::as_i64)
        .filter(|limit| *limit > 0)
    {
        let mut rate_limit = json!({
            "limit": limit,
            "recentCount": result.pointer("/rateLimit/recentCount").and_then(Value::as_i64).unwrap_or(0),
        });
        for (key, source) in [
            ("model", "model"),
            ("poolLabel", "poolLabel"),
            ("resetAt", "resetAt"),
            ("resetTimeZone", "resetTimeZone"),
        ] {
            if let Some(value) = result
                .pointer(&format!("/rateLimit/{source}"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
            {
                rate_limit[key] = json!(value);
            }
        }
        out["rateLimit"] = rate_limit;
    }
    if status == "active" && !model.is_empty() {
        update_connection_freebuff_model(state, &conn.id, model);
    } else if matches!(status.as_str(), "none" | "unauthorized" | "banned") {
        update_connection_freebuff_model(state, &conn.id, "");
    }
    Json(out).into_response()
}

/// Go `freebuffConnectionToken`: the bearer stored on a Freebuff connection, whichever of the
/// `authToken` / `accessToken` / `apiKey` spellings it carries.
fn connection_token(data: &str) -> String {
    let data: Value = serde_json::from_str(data).unwrap_or(Value::Null);
    ["authToken", "accessToken", "apiKey"]
        .into_iter()
        .find_map(|key| {
            data.get(key)
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
        })
        .unwrap_or_default()
        .to_owned()
}

async fn session_switch(State(ctx): State<Ctx>, body: Bytes) -> axum::response::Response {
    let (state, api_base) = (&ctx.state, ctx.bases.api.clone());
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let model = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if model.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing model");
    }
    let connection_id = request
        .get("connectionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .or_else(|| request.get("connection_id").and_then(Value::as_str))
        .unwrap_or_default();
    let connection = if connection_id.is_empty() {
        match state.repo.get_provider_connections_in_scope("freebuff", true, None) {
            Ok(connections) => connections.into_iter().next(),
            Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to query connections"),
        }
    } else {
        match state.repo.get_provider_connection_by_id(connection_id) {
            Ok(connection) => connection,
            Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to query connection"),
        }
    };
    let Some(connection) = connection else {
        return error(StatusCode::NOT_FOUND, "freebuff connection not found");
    };
    let token = connection_token(&connection.data);
    let token = token.as_str();
    if token.is_empty() {
        return error(StatusCode::BAD_REQUEST, "freebuff connection has no auth token");
    }
    let session_url = format!("{}/api/v1/freebuff/session", api_base.trim_end_matches('/'));
    let response = match state
        .http
        .get(session_url)
        .bearer_auth(token)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(response) => response,
        Err(err) => {
            return error(StatusCode::BAD_GATEWAY, format!("freebuff session request failed: {err}"));
        }
    };
    let current = match response.status().as_u16() {
        401 | 403 | 404 => None,
        200 => match response.json::<Value>().await {
            Ok(value) => {
                let model = value
                    .get("currentModel")
                    .or_else(|| value.get("model"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let status = value.get("status").and_then(Value::as_str).unwrap_or_default();
                if status.eq_ignore_ascii_case("active")
                    || (status.is_empty() && (!model.is_empty() || value.get("instanceId").is_some()))
                {
                    Some(value)
                } else {
                    None
                }
            }
            Err(_) => return error(StatusCode::BAD_GATEWAY, "parse freebuff session response failed"),
        },
        status => return error(StatusCode::BAD_GATEWAY, format!("freebuff session returned {status}")),
    };
    if let Some(current) = &current {
        let current_model = current
            .get("currentModel")
            .or_else(|| current.get("model"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if current_model == model {
            let text = |key: &str| current.get(key).and_then(Value::as_str).unwrap_or_default();
            return Json(json!({
                "status": "active",
                "currentModel": current_model,
                "instanceId": text("instanceId"),
                "expiresAt": text("expiresAt"),
                "switched": false,
            }))
            .into_response();
        }
    }
    let instance_id = current
        .as_ref()
        .and_then(|session| session.get("instanceId"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let client = busbar_executor::relay::EgressClient::direct(state.http.clone());
    let store = busbar_executor::lease_store();
    let switch_headers: [(String, String); 0] = [];
    let switched = busbar_executor::switch_freebuff_model(
        store.as_ref(), &client, &api_base, token, instance_id, model, &switch_headers,
    )
    .await;
    let switched = match switched {
        Ok(result) => result,
        Err(err) => return error(StatusCode::BAD_GATEWAY, format!("freebuff model switch failed: {err}")),
    };
    update_connection_freebuff_model(state, &connection.id, model);
    let mut response = json!({
        "status": "active",
        "currentModel": switched.model,
        "instanceId": switched.instance_id,
        "switched": true,
    });
    if switched.expires_at > SystemTime::UNIX_EPOCH {
        response["expiresAt"] = json!(chrono::DateTime::<chrono::Utc>::from(switched.expires_at).to_rfc3339());
    }
    if switched.freebucks_refund > 0 {
        response["freebucksRefund"] = json!(switched.freebucks_refund);
    }
    Json(response).into_response()
}

fn update_connection_freebuff_model(state: &ApiState, id: &str, model: &str) {
    let Ok(Some(connection)) = state.repo.get_provider_connection_by_id(id) else {
        return;
    };
    let mut data: Map<String, Value> = serde_json::from_str(&connection.data).unwrap_or_default();
    // Go `updateConnectionFreebuffModel`: re-announcing the model already stored is a no-op.
    if !model.is_empty() && data.get("freebuffModel").and_then(Value::as_str) == Some(model) {
        return;
    }
    let mut provider_data = data
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned();
    for target in std::iter::once(&mut data).chain(provider_data.as_mut()) {
        if model.is_empty() {
            target.remove("freebuffModel");
            target.remove("assignedModel");
        } else {
            target.insert("freebuffModel".into(), json!(model));
            target.insert("assignedModel".into(), json!(model));
        }
    }
    if let Some(provider_data) = provider_data {
        data.insert("providerSpecificData".into(), Value::Object(provider_data));
    }
    let _ = state.repo.update_connection_data(&connection.id, &data);
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}
fn parse_millis(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(value) => value.parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod switch_tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use std::sync::Arc;
    use tower::ServiceExt;

    // go: internal/handlers/oauth/freebuff_session_switch_test.go::TestHandleFreebuffSessionSwitch_ReleasesHeldSeatAndAdmitsNewModel
    #[tokio::test]
    async fn session_switch_releases_held_seat_then_admits_requested_model() {
        let (state, _dir) = crate::test_support::test_state();
        busbar_db::schema::ensure_upstream_leases(&state.db).unwrap();
        let connection = serde_json::json!({
            "authToken": "tok-1",
            "providerSpecificData": {"keep": true}
        });
        state.repo.create_provider_connection(
            "freebuff-switch", "freebuff", "oauth", "Freebuff", None,
            connection.as_object().unwrap(),
        ).unwrap();

        let (released, admitted) = (Arc::new(std::sync::Mutex::new(String::new())), Arc::new(std::sync::Mutex::new(String::new())));
        let (release_seen, admit_seen) = (released.clone(), admitted.clone());
        let upstream = axum::Router::new().fallback(move |method: http::Method, uri: axum::http::Uri, headers: axum::http::HeaderMap| {
            let (release_seen, admit_seen) = (release_seen.clone(), admit_seen.clone());
            async move {
                match (method.as_str(), uri.path()) {
                    ("GET", "/api/v1/freebuff/session") => http::Response::builder().status(200).header("content-type", "application/json").body(Body::from(r#"{"status":"active","currentModel":"model-a","instanceId":"i-old","expiresAt":"2030-01-01T00:00:00Z"}"#)).unwrap(),
                    ("DELETE", "/api/v1/freebuff/session/attempt") => {
                        *release_seen.lock().unwrap() = format!("{} {}", headers.get("x-freebuff-instance-id").unwrap().to_str().unwrap(), headers.get("authorization").unwrap().to_str().unwrap());
                        http::Response::builder().status(200).header("content-type", "application/json").body(Body::from(r#"{"freebucksRefund":5}"#)).unwrap()
                    }
                    ("POST", "/api/v1/freebuff/session/admission") => {
                        *admit_seen.lock().unwrap() = headers.get("x-freebuff-model").unwrap().to_str().unwrap().to_owned();
                        http::Response::builder().status(200).header("content-type", "application/json").body(Body::from(r#"{"status":"active","instanceId":"i-new","currentModel":"model-b","expiresAt":"2030-01-01T01:00:00Z"}"#)).unwrap()
                    }
                    _ => http::Response::builder().status(404).body(Body::empty()).unwrap(),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { let _ = axum::serve(listener, upstream).await; });
        let base = format!("http://{addr}");
        let response = routes_at(state.clone(), Bases { auth: base.clone(), api: base })
            .oneshot(Request::builder().method("POST").uri("/api/oauth/freebuff/session/switch").header("content-type", "application/json").body(Body::from(r#"{"connectionId":"freebuff-switch","model":"model-b"}"#)).unwrap())
            .await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["switched"], true);
        assert_eq!(body["currentModel"], "model-b");
        assert_eq!(body["instanceId"], "i-new");
        assert_eq!(body["freebucksRefund"], 5);
        assert_eq!(*released.lock().unwrap(), "i-old Bearer tok-1");
        assert_eq!(*admitted.lock().unwrap(), "model-b");
        let stored = state.repo.get_provider_connection_by_id("freebuff-switch").unwrap().unwrap();
        let data: Value = serde_json::from_str(&stored.data).unwrap();
        assert_eq!(data["freebuffModel"], "model-b");
        assert_eq!(data["assignedModel"], "model-b");
        assert_eq!(data["providerSpecificData"]["keep"], true);
        assert_eq!(data["providerSpecificData"]["freebuffModel"], "model-b");
    }
}
