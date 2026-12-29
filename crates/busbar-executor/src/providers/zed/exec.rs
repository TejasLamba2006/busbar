//! Zed Cloud serving lane (Go `zed.go`). A completion is two calls behind two auth layers:
//!
//! ```text
//! layer 1  Authorization: {user_id} {access_token}   POST /client/llm_tokens
//! layer 2  Authorization: Bearer {llm_token}         POST /completions
//! ```
//!
//! and the model call takes a Zed envelope wrapping the provider-native body. The reply is
//! translated back to the client's wire format as it streams.

use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, Method};
use busbar_core::{ClientFormat, Error, Result};
use busbar_translator::{claude, responses};
use serde_json::Value;

use super::auth::{COMPLETIONS_PATH, Creds, DEFAULT_ORIGIN, Rejection, TokenError, llm_token};
use super::model::{Wire, resolve_wire_model};
use super::net::{Net, read_bounded};
use super::relay::relay;
use super::request::{body_is_claude, build_completion_body};
use super::response::{Delivery, answer, rebuilt_headers};
use crate::sse_inband::upstream_failure;
use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse};

const USER_AGENT: &str = "9router/zed";
const ZED_VERSION: &str = "0.200.0";
/// Zed's status-protocol headers: without them a failed completion can be reported only as a
/// dropped stream.
const EXPIRED_TOKEN_HEADER: &str = "x-zed-expired-token";
const OUTDATED_TOKEN_HEADER: &str = "x-zed-outdated-token";

/// The account/model API origin of the connection's base URL: the registry points the base URL at
/// `/completions`, but the two Zed APIs live at fixed paths under one host.
pub(super) fn origin_of(base_url: &str) -> String {
    match url::Url::parse(base_url.trim()) {
        Ok(url) if url.host_str().is_some() => {
            let port = url
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            format!(
                "{}://{}{port}",
                url.scheme(),
                url.host_str().unwrap_or_default()
            )
        }
        _ => DEFAULT_ORIGIN.to_owned(),
    }
}

fn client_error(error: Error) -> Error {
    match error {
        Error::BadRequest(message) => upstream_failure(400, &message),
        other => other,
    }
}

/// The request in the Chat shape (or, for a Messages client on the Anthropic wire, its own) the
/// envelope builders start from. The second value says the body is already a Messages request.
fn provider_input(req: &ExecRequest, wire: &Wire) -> Result<(Vec<u8>, bool)> {
    let bytes = serde_json::to_vec(&req.body)?;
    Ok(match req.client_format {
        ClientFormat::Chat => (bytes, false),
        ClientFormat::Responses => (responses::responses_to_chat_request(&bytes)?.body, false),
        ClientFormat::Claude if wire.provider == "anthropic" => (bytes, true),
        ClientFormat::Claude => (
            serde_json::to_vec(&claude::translate_claude_to_openai_request_for(
                &req.body,
                &req.provider,
                &req.model,
            ))?,
            false,
        ),
    })
}

fn rejected(rejection: Rejection, metrics: Arc<ExecMetrics>) -> ExecResponse {
    ExecResponse {
        status: rejection.status,
        headers: rejection.headers,
        body: ExecBody::Buffered(rejection.body),
        metrics,
    }
}

fn header_value(value: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(value).map_err(|_| Error::bad_request("zed: header value is not valid"))
}

/// `POST /completions` with the layer-2 bearer token. The token is passed in so the caller owns
/// the refresh policy: one mint, one replay, no nested retries.
async fn post_completion(
    net: &Net,
    req: &ExecRequest,
    creds: &Creds,
    token: &str,
    envelope: &[u8],
) -> Result<reqwest::Response> {
    let mut headers = HeaderMap::new();
    let mut put = |name: &'static str, value: &str| -> Result<()> {
        headers.insert(HeaderName::from_static(name), header_value(value)?);
        Ok(())
    };
    put("content-type", "application/json")?;
    put("accept", "application/x-ndjson, text/event-stream, */*")?;
    put("authorization", &format!("Bearer {token}"))?;
    put("user-agent", USER_AGENT)?;
    put("x-zed-version", ZED_VERSION)?;
    put("x-zed-client-supports-status-messages", "true")?;
    put(
        "x-zed-client-supports-stream-ended-request-completion-status",
        "true",
    )?;
    put("x-zed-client-supports-x-ai", "true")?;
    creds.apply_system_id(&mut headers);
    for (name, value) in &req.upstream.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
            Error::bad_request(format!("invalid upstream header name: {error}"))
        })?;
        headers.insert(name, header_value(value)?);
    }
    // An event stream behind an edge that gzips it would arrive as one buffered burst.
    headers
        .entry(http::header::ACCEPT_ENCODING)
        .or_insert(HeaderValue::from_static("identity"));
    net.send(
        Method::POST,
        COMPLETIONS_PATH,
        headers,
        Some(envelope.to_vec()),
    )
    .await
}

/// A 401, or an expired/outdated-token header, on the model call means the cached LLM token is
/// dead (revoked, or expired earlier than its `exp` claim promised).
fn needs_token_refresh(response: &reqwest::Response) -> bool {
    !response.status().is_success()
        && (response.status().as_u16() == 401
            || [EXPIRED_TOKEN_HEADER, OUTDATED_TOKEN_HEADER]
                .iter()
                .any(|name| {
                    response
                        .headers()
                        .get(*name)
                        .is_some_and(|value| !value.is_empty())
                }))
}

pub(super) async fn run(req: ExecRequest) -> Result<ExecResponse> {
    let creds = Creds::from_request(&req);
    if creds.access_token.is_empty() || creds.user_id.is_empty() {
        return Err(Error::Upstream {
            status: 401,
            body: r#"{"error":{"message":"zed: connection is missing the access token or user id","type":"auth_error","code":401}}"#.into(),
        });
    }
    let requested = match req.model.trim() {
        "" => req
            .body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        model => model.to_owned(),
    };
    let net = Net::new(&req, origin_of(&req.upstream.url));
    let metrics = Arc::new(ExecMetrics::default());
    // The account's live catalogue decides the wire dialect first, so a model id is never guessed
    // against the wrong provider.
    let wire = resolve_wire_model(&net, &creds, &requested).await;
    if wire.provider.is_empty() {
        return Err(upstream_failure(
            400,
            &format!("zed: model {requested:?} is not served by Zed (unknown provider)"),
        ));
    }
    let (input, claude_native) = provider_input(&req, &wire)?;
    let envelope = build_completion_body(
        &input,
        &wire,
        &req.session_id,
        &req.api_key_id,
        claude_native || body_is_claude(&input),
    )
    .map_err(client_error)?;

    let mut token = match llm_token(&net, &creds, None).await {
        Ok(token) => token,
        Err(TokenError::Rejected(rejection)) => return Ok(rejected(rejection, metrics)),
        Err(TokenError::Failed(error)) => return Err(error),
    };
    let mut response = post_completion(&net, &req, &creds, &token, &envelope).await?;
    if needs_token_refresh(&response) {
        // Mint once more and replay; a token the account layer refuses is not replayed.
        token = match llm_token(&net, &creds, Some(&token)).await {
            Ok(token) => token,
            Err(TokenError::Rejected(rejection)) => return Ok(rejected(rejection, metrics)),
            Err(TokenError::Failed(error)) => return Err(error),
        };
        response = post_completion(&net, &req, &creds, &token, &envelope).await?;
    }

    let status = response.status().as_u16();
    let headers = response.headers().clone();
    crate::header_quota_capture::capture_quota_headers(&req, &headers);
    let idle = crate::executors::provider_stall_timeout(&req);
    if !response.status().is_success() {
        let body = read_bounded(
            response,
            busbar_policy::constants::MAX_UPSTREAM_BODY_BYTES,
            idle,
        )
        .await?;
        return Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Buffered(body),
            metrics,
        });
    }
    let delivery = Delivery {
        status,
        headers: &headers,
        wire: &wire,
        client: req.client_format,
        request: &req.body,
        model: &req.model,
        api_key_id: &req.api_key_id,
        idle,
        started: req.started,
        metrics: metrics.clone(),
    };
    if req.stream {
        let upstream = Box::pin(
            response
                .bytes_stream()
                .map(|chunk| chunk.map_err(|error| error.to_string())),
        );
        let stream = relay(upstream, &delivery);
        return Ok(ExecResponse {
            status,
            headers: rebuilt_headers(&headers, "text/event-stream"),
            body: ExecBody::Stream(stream),
            metrics,
        });
    }
    let data: Bytes = read_bounded(
        response,
        busbar_policy::constants::MAX_UPSTREAM_BODY_BYTES,
        idle,
    )
    .await?;
    answer(delivery, &data).await
}
