//! The inbound tap (Go `guardrails.Inbound`, mounted after auth and the rate limiter).

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use bytes::Bytes;
use busbar_auth::AuthenticatedApiKey;
use busbar_db::settings::SettingsData;
use busbar_policy::guardrails::{Direction, Inbound, MAX_SCAN_BODY, MaskAllow, Switch, Target, inbound};

use super::audit;
use crate::ChatState;
use crate::service::error_response;

/// Scan a request body against the key's policy. Returns the body to hand on (rewritten when a
/// mask action fired) with the masked originals, or the 400 a block answers with.
///
/// A request with no policy in play returns at once with nothing read, resolved or copied.
pub fn scan_inbound(
    state: &ChatState,
    settings: Option<&SettingsData>,
    api_key_id: &str,
    request_id: &str,
    body: Bytes,
) -> Result<(Bytes, Option<MaskAllow>), Response> {
    if !state.guardrail_policies.has_policies() {
        return Ok((body, None));
    }
    let enabled = settings.is_none_or(SettingsData::guardrails_enabled);
    let switch: Switch = Arc::new(move || enabled);
    let audit = audit::sink(state, Direction::Inbound, request_id);
    let target = Target {
        api_key_id: api_key_id.to_owned(),
        ..Target::default()
    };
    match inbound(
        Some(&*state.guardrail_policies),
        Some(&audit),
        Some(&switch),
        None,
        &target,
        &body,
    ) {
        Inbound::Reject { status, message } => Err(error_response(
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
            &message,
        )),
        Inbound::Forward {
            body: rewritten,
            mask_allow,
        } => Ok((Bytes::from(rewritten), mask_allow)),
    }
}

/// The same tap as middleware, for the engine routes that do not go through the chat handler.
pub async fn inbound_layer(
    State(state): State<ChatState>,
    request: Request,
    next: Next,
) -> Response {
    let scannable = matches!(
        *request.method(),
        Method::POST | Method::PUT | Method::PATCH
    ) && state.guardrail_policies.has_policies()
        && !is_multipart(&request)
        && declared_length(&request).is_none_or(|length| length <= MAX_SCAN_BODY);
    if !scannable {
        return next.run(request).await;
    }
    let (mut parts, body) = request.into_parts();
    // The server's body limit already bounds what is buffered here.
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return error_response(StatusCode::BAD_REQUEST, "invalid request body");
    };
    let key_id = parts
        .extensions
        .get::<AuthenticatedApiKey>()
        .map_or("", |key| key.0.id.as_str());
    let request_id = parts
        .headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let settings = state.settings().ok();
    match scan_inbound(&state, settings.as_ref(), key_id, request_id, bytes) {
        Err(refusal) => refusal,
        Ok((body, _)) => {
            parts.headers.insert(header::CONTENT_LENGTH, body.len().into());
            next.run(Request::from_parts(parts, Body::from(body))).await
        }
    }
}

fn is_multipart(request: &Request) -> bool {
    request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("multipart/"))
}

fn declared_length(request: &Request) -> Option<usize> {
    request
        .headers()
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}
