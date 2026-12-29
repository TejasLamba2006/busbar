//! The dashboard Playground: one route per kind, each running the gateway's own `/v1` handler
//! with the chosen key, so key rules, usage and logs apply as for any caller (limits are applied
//! by the server's `playground_limits` layer). Gateway rules are Busbar's
//! `src/lib/playgroundGateway.js`, without its borrowed unrestricted key.

mod models;
mod ops;

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::DateTime;
use busbar_auth::{AuthenticatedApiKey, client_routes::Principal};
use busbar_db::repo::ApiKey;
use serde::Deserialize;
use serde_json::Value;
use tower::ServiceExt;

use crate::{ApiState, media::error_json::json_error};

/// Busbar `MAX_PLAYGROUND_BODY_BYTES`.
const MAX_BODY_BYTES: usize = 50 * 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    /// The key a turn runs on. A client session always runs on its own.
    key_id: Option<String>,
    /// `GET /api/playground/models` only.
    kind: Option<String>,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/playground/chat", post(chat))
        .route("/api/playground/models", get(models::list))
        .merge(ops::routes())
}

/// What every POST checks before it reads anything.
fn admit_post(headers: &HeaderMap, body: &Bytes) -> Result<(), Response> {
    if !busbar_auth::same_origin(headers) {
        return Err(json_error(StatusCode::FORBIDDEN, "Origin not allowed"));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(json_error(StatusCode::PAYLOAD_TOO_LARGE, "Playground request exceeds 50 MB"));
    }
    Ok(())
}

/// The key a request runs on: a client session's own, else the one named, else none (the
/// operator's global scope). `path` is the `/v1` route it will run, for the key's endpoint list.
async fn playground_key(
    state: &ApiState,
    principal: &Principal,
    key_id: Option<&str>,
    path: &str,
) -> Result<Option<ApiKey>, Response> {
    let named = key_id.filter(|id| !id.is_empty());
    let id = match principal {
        Principal::Client(session) => {
            if named.is_some_and(|id| id != session.key_id) {
                return Err(json_error(StatusCode::FORBIDDEN, "A client session runs on its own API key only."));
            }
            session.key_id.clone()
        }
        _ => match named {
            Some(id) => id.to_owned(),
            None => return Ok(None),
        },
    };
    let repo = state.repo.clone();
    // Go answers a failed lookup the same as a missing row: the key cannot scope the turn.
    let key = match tokio::task::spawn_blocking(move || repo.get_api_key_by_id(&id)).await {
        Ok(Ok(Some(key))) if key.is_active == 1 => key,
        _ => return Err(json_error(StatusCode::BAD_REQUEST, "unknown or inactive key")),
    };
    if let Some(expires) = key.extra.get("expiresAt").and_then(Value::as_str).filter(|value| !value.is_empty())
        && DateTime::parse_from_rfc3339(expires).map_or(true, |expires| chrono::Utc::now() >= expires)
    {
        return Err(json_error(StatusCode::BAD_REQUEST, "expired API key"));
    }
    if let Some(rule) = key.refused_rule() {
        return Err(json_error(StatusCode::FORBIDDEN, format!("This API key is refused. It has {rule}.")));
    }
    if let Some(endpoint) = key.refused_endpoint(path) {
        return Err(json_error(StatusCode::FORBIDDEN, format!("API key is not authorized for endpoint {endpoint}")));
    }
    Ok(Some(key))
}

/// The request the `/v1` handler sees: nothing of the browser's but the body it sent.
fn inner_request(path: &str, content_type: &str, body: Body, key: Option<ApiKey>) -> Result<Request<Body>, Response> {
    let mut request = Request::post(path)
        .header(header::CONTENT_TYPE, content_type)
        .body(body)
        .map_err(|_| json_error(StatusCode::BAD_REQUEST, "invalid content type"))?;
    if let Some(key) = key {
        request.extensions_mut().insert(AuthenticatedApiKey(key));
    }
    Ok(request)
}

/// Strips the account that served the call and keeps the answer out of caches.
fn outward(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.remove("x-busbar-connection-id");
    headers.remove("x-connection-id");
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

/// One chat turn: the body is an OpenAI chat request, plus `keyId` as the older form of `?keyId=`.
async fn chat(
    State(state): State<ApiState>,
    principal: Principal,
    Query(params): Query<Params>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = admit_post(&headers, &body) {
        return response;
    }
    let Ok(Value::Object(mut payload)) = serde_json::from_slice::<Value>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let body_key = match payload.remove("keyId") {
        Some(Value::String(id)) if !id.is_empty() => Some(id),
        _ => None,
    };
    let model = payload.get("model").and_then(Value::as_str).unwrap_or_default();
    if model.is_empty() || payload.get("messages").and_then(Value::as_array).is_none_or(Vec::is_empty) {
        return json_error(StatusCode::BAD_REQUEST, "model and messages are required");
    }
    // The limits were charged to the query's key, so the body cannot name another.
    if params.key_id.is_some() && body_key.is_some() && params.key_id != body_key {
        return json_error(StatusCode::BAD_REQUEST, "keyId differs between query and body");
    }
    if models::is_media_model(model) {
        return json_error(StatusCode::BAD_REQUEST, "Model is not available for chat");
    }
    let key_id = params.key_id.or(body_key);
    let key = match playground_key(&state, &principal, key_id.as_deref(), "/chat/completions").await {
        Ok(key) => key,
        Err(response) => return response,
    };
    let inner = match inner_request("/chat/completions", "application/json", Body::from(Value::Object(payload).to_string()), key) {
        Ok(inner) => inner,
        Err(response) => return response,
    };
    let Ok(response) = busbar_chat::routes().with_state(state.chat.clone()).oneshot(inner).await;
    outward(response.into_response())
}

#[cfg(test)]
mod tests {
    use busbar_auth::same_origin;
    use axum::http::HeaderMap;

    #[test]
    fn only_the_dashboards_own_origin_posts() {
        let headers = |pairs: &[(&'static str, &str)]| {
            pairs.iter().map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap())).collect::<HeaderMap>()
        };
        assert!(same_origin(&headers(&[("host", "gw.test:20130")])));
        assert!(same_origin(&headers(&[("host", "gw.test"), ("origin", "https://gw.test")])));
        assert!(same_origin(&headers(&[("host", "in"), ("x-forwarded-host", "gw.test"), ("origin", "https://gw.test")])));
        assert!(!same_origin(&headers(&[("host", "gw.test"), ("origin", "https://evil.test")])));
        assert!(!same_origin(&headers(&[("host", "gw.test"), ("origin", "http://gw.test"), ("x-forwarded-proto", "https")])));
        assert!(!same_origin(&headers(&[("host", "gw.test"), ("origin", "null")])));
        assert!(same_origin(&headers(&[("host", "api.test"), ("origin", "http://ui.test"), ("sec-fetch-site", "same-origin")])));
        assert!(!same_origin(&headers(&[("host", "gw.test"), ("sec-fetch-site", "same-site")])));
    }
}
