//! Port of `internal/proxy/gemini.go` (`ForwardGemini`, `ForwardGeminiContinuation`): the
//! Gemini-native request lane for plain Gemini, Cloud Code (gemini-cli) and the Antigravity
//! envelope, with the lane's own error handling (bare-429 re-send under a budget, local replay of
//! refused requests, thought-signature fallbacks, transient transport failures).

use std::{collections::BTreeMap, time::Duration};

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, header};
use busbar_core::Error;
use busbar_translator::gemini::{self, DEFAULT_THINKING_SIGNATURE, antigravity as ag, cli};
use serde_json::{Value, value::RawValue};

use crate::{
    antigravity429::{self, Budget},
    gemini_stores::GEMINI_STORES,
};

/// The connection-data key the chat layer sets when the request's jailbreak preset turns Gemini's
/// safety filters off (Go `translator.WithGeminiSafety`, a request-context flag there).
pub const GEMINI_SAFETY_KEY: &str = "geminiSafety";

/// Go `translator.GeminiSafetyRequested`.
pub(crate) fn safety_requested(conn_data: &serde_json::Map<String, Value>) -> bool {
    conn_data.get(GEMINI_SAFETY_KEY).and_then(Value::as_bool) == Some(true)
}

const ERROR_BODY_LIMIT: usize = 1 << 20;
const ANTIGRAVITY_CLI_USER_AGENT: &str = "antigravity/cli/1.5.9 (aidev_client; os_type=windows; arch=amd64; cl=1021519450; auth_method=consumer)";

/// One Gemini-native forward (Go `ForwardGemini` arguments plus the connection's config).
pub(crate) struct GeminiCall<'a> {
    pub base_url: &'a str,
    /// `cfg.Format == "gemini-cli"`: Cloud Code Assist envelope.
    pub cli: bool,
    pub api_key: &'a str,
    pub stream: bool,
    /// Non-empty routes through the Antigravity (or Cloud Code) envelope.
    pub project_id: &'a str,
    pub model: &'a str,
    pub api_key_id: &'a str,
    pub session_id: &'a str,
    pub connection_id: &'a str,
    pub header_overrides: &'a [(String, String)],
    pub max_429_attempts: usize,
    pub header_timeout: Duration,
    /// The request's jailbreak preset asked for `BLOCK_NONE` safety settings.
    pub safety: bool,
}

/// A non-200 upstream answer, or a failure the lane itself produced (`local`).
#[derive(Debug)]
pub(crate) struct UpstreamFailure {
    pub status: u16,
    pub body: Bytes,
    pub headers: HeaderMap,
    #[cfg_attr(not(test), expect(dead_code, reason = "Go Gemini errors distinguish local failures from upstream responses"))]
    pub local: bool,
}

#[derive(Debug)]
pub(crate) enum LaneError {
    Upstream(UpstreamFailure),
    /// Header timeout, reset, refused or EOF: the combo layer fails over on it (retryable 502).
    Transient(String),
    Failed(Error),
}

impl From<Error> for LaneError {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

fn local_failure(status: u16, message: &str) -> LaneError {
    let body = serde_json::json!({"error": {"message": message, "type": "invalid_request_error", "code": status}});
    LaneError::Upstream(UpstreamFailure {
        status,
        body: Bytes::from(body.to_string()),
        headers: HeaderMap::new(),
        local: true,
    })
}

/// Go `isTransientGeminiTransportError`.
pub(crate) fn is_transient_transport_error(message: &str, timed_out: bool) -> bool {
    if timed_out {
        return true;
    }
    let message = message.to_lowercase();
    [
        "http2: timeo",
        "timeout awaiting response headers",
        "awaiting response headers",
        "server closed idle connection",
        "eof",
        "connection reset by peer",
        "connection refused",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn error_chain(error: &reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(next) = source {
        message.push_str(": ");
        message.push_str(&next.to_string());
        source = next.source();
    }
    message
}

/// Replaces every `thoughtSignature` / `thought_signature` value (Go `ReplaceThoughtSignatures`).
fn replace_thought_signatures(value: &mut Value, replacement: &str) {
    match value {
        Value::Object(object) => {
            for key in ["thoughtSignature", "thought_signature"] {
                if let Some(slot) = object.get_mut(key) {
                    *slot = Value::String(replacement.to_owned());
                }
            }
            object
                .values_mut()
                .for_each(|item| replace_thought_signatures(item, replacement));
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| replace_thought_signatures(item, replacement)),
        _ => {}
    }
}

/// Go `injectGeminiContinuationToken`: the token goes inside `request` for the Cloud Code /
/// Antigravity envelopes and at the top level for a plain body; every other member keeps its
/// original bytes (a thought signature must never be re-encoded).
pub(crate) fn inject_continuation_token(body: &[u8], token: &str) -> Vec<u8> {
    if token.is_empty() {
        return body.to_vec();
    }
    let Ok(quoted) = serde_json::to_string(token) else {
        return body.to_vec();
    };
    let Ok(raw_token) = RawValue::from_string(quoted) else {
        return body.to_vec();
    };
    let Ok(mut envelope) = serde_json::from_slice::<BTreeMap<String, Box<RawValue>>>(body) else {
        return body.to_vec();
    };
    if let Some(request) = envelope
        .get("request")
        .filter(|raw| raw.get().trim_start().starts_with('{'))
    {
        let Ok(mut inner) = serde_json::from_str::<BTreeMap<String, Box<RawValue>>>(request.get())
        else {
            return body.to_vec();
        };
        inner.insert("continuationToken".into(), raw_token);
        let Ok(encoded) = serde_json::to_string(&inner).and_then(RawValue::from_string) else {
            return body.to_vec();
        };
        envelope.insert("request".into(), encoded);
    } else {
        envelope.insert("continuationToken".into(), raw_token);
    }
    serde_json::to_vec(&envelope).unwrap_or_else(|_| body.to_vec())
}

/// Go `geminiNativeRequestBody`: the body the lane sends and whether it still streams.
pub(crate) fn native_request_body(
    call: &GeminiCall<'_>,
    body: &Value,
) -> Result<(Vec<u8>, bool), Error> {
    let mut model = call.model.to_owned();
    if !call.project_id.is_empty() {
        model = ag::antigravity_tiered_model(&model, body);
    }
    if !call.project_id.is_empty() && ag::image::is_antigravity_image_model(&model) {
        let (clean_model, aspect_ratio) = ag::image::parse_image_config(&model);
        let prompt = body
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|prompt| !prompt.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                body.get("messages")?
                    .as_array()?
                    .iter()
                    .filter_map(|message| {
                        message
                            .get("content")?
                            .as_str()
                            .filter(|text| !text.is_empty())
                    })
                    .next_back()
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        let wrapped = ag::image::wrap_antigravity_image_request(
            &prompt,
            "",
            call.project_id,
            &clean_model,
            &aspect_ratio,
            call.session_id,
        );
        return Ok((serde_json::to_vec(&wrapped)?, false));
    }
    let context = gemini::GeminiContext {
        stores: &GEMINI_STORES,
        caps: &gemini::ProviderCaps,
        thinking: &gemini::ProviderThinkingPlanner,
        session_id: call.session_id,
        api_key_id: call.api_key_id,
    };
    let mut translated = gemini::translate_openai_to_gemini(body, &context)?;
    if call.safety {
        gemini::apply_safety_settings(&mut translated);
    }
    let send = if call.cli {
        cli::wrap_for_gemini_cli(&serde_json::to_vec(&translated)?, call.project_id, &model)?
    } else if !call.project_id.is_empty() {
        serde_json::to_vec(&ag::wrap_for_antigravity(
            &translated,
            call.project_id,
            &model,
            call.session_id,
        ))?
    } else {
        serde_json::to_vec(&translated)?
    };
    Ok((send, call.stream))
}

fn request_url(call: &GeminiCall<'_>, stream: bool) -> Result<String, LaneError> {
    let mut base = call.base_url.trim_end_matches('/');
    if let Some(at) = base.find("/v1beta/openai").or_else(|| base.find("/v1/")) {
        base = &base[..at];
    }
    let action = if stream {
        "streamGenerateContent?alt=sse"
    } else {
        "generateContent"
    };
    Ok(if call.cli {
        format!("{base}:{action}")
    } else if !call.project_id.is_empty() {
        format!("{base}/v1internal:{action}")
    } else {
        let segment = crate::model_path::model_url_segment(call.model)
            .map_err(|error| local_failure(422, &error.to_string()))?;
        format!("{base}/v1beta/models/{segment}:{action}")
    })
}

fn request_headers(call: &GeminiCall<'_>, stream: bool) -> Result<HeaderMap, LaneError> {
    let invalid = |what: &str| {
        LaneError::Failed(Error::bad_request(format!(
            "invalid gemini lane header {what}"
        )))
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", call.api_key))
            .map_err(|_| invalid("authorization"))?,
    );
    headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static(ANTIGRAVITY_CLI_USER_AGENT),
    );
    headers.insert(
        header::ACCEPT,
        HeaderValue::from_static(if stream {
            "text/event-stream"
        } else {
            "application/json"
        }),
    );
    if stream {
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
    }
    if call.cli {
        headers.insert(
            header::USER_AGENT,
            HeaderValue::from_str(&cli::gemini_cli_user_agent(call.model))
                .map_err(|_| invalid("user-agent"))?,
        );
        headers.insert(
            "x-goog-api-client",
            HeaderValue::from_static(cli::GEMINI_CLI_API_CLIENT),
        );
    }
    for (name, value) in call.header_overrides {
        headers.insert(
            HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid(name))?,
            HeaderValue::from_str(value).map_err(|_| invalid(name))?,
        );
    }
    Ok(headers)
}

async fn read_capped(response: reqwest::Response) -> Result<Bytes, reqwest::Error> {
    use futures::StreamExt;
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk?);
        if body.len() >= ERROR_BODY_LIMIT {
            body.truncate(ERROR_BODY_LIMIT);
            break;
        }
    }
    Ok(Bytes::from(body))
}

struct Lane<'a> {
    client: &'a crate::relay::EgressClient,
    call: &'a GeminiCall<'a>,
    url: String,
    headers: HeaderMap,
}

impl Lane<'_> {
    async fn post(&self, body: &[u8]) -> Result<reqwest::Response, LaneError> {
        let send = self
            .client
            .post(&self.url)
            .headers(self.headers.clone())
            .body(body.to_vec())
            .send();
        match crate::connect_budget::until_headers(self.call.header_timeout, send).await {
            Err(_) => Err(LaneError::Transient(
                "timeout awaiting response headers".into(),
            )),
            Ok(Err(error)) => {
                let error = error.without_url();
                let message = error_chain(&error);
                if is_transient_transport_error(&message, error.is_timeout()) {
                    Err(LaneError::Transient(message))
                } else {
                    Err(LaneError::Failed(Error::Transport(format!(
                        "upstream request: {message}"
                    ))))
                }
            }
            Ok(Ok(response)) => Ok(response),
        }
    }

    /// Reads a non-200 response into the failure the caller sees.
    async fn failure(&self, response: reqwest::Response) -> Result<UpstreamFailure, LaneError> {
        let status = response.status().as_u16();
        let mut headers = response.headers().clone();
        let body = read_capped(response).await.map_err(|error| {
            LaneError::Failed(Error::Transport(format!(
                "upstream returned {status} and body read failed: {error}"
            )))
        })?;
        let body = crate::gzip::unwrap_identity_gzip(&self.headers, &mut headers, body);
        Ok(UpstreamFailure {
            status,
            body,
            headers,
            local: false,
        })
    }
}

/// Go `ForwardGemini`: translate `body` (OpenAI chat) and send it down the lane.
pub(crate) async fn forward_gemini(
    client: &crate::relay::EgressClient,
    call: &GeminiCall<'_>,
    body: &Value,
) -> Result<(reqwest::Response, bool), LaneError> {
    let (send_body, stream) = native_request_body(call, body)?;
    send_native(client, call, body, &send_body, stream).await
}

/// Go `ForwardGeminiContinuation`: the next hop of a long decode, re-sending the identical request
/// with `token` inside the envelope's `request` member.
pub(crate) async fn forward_gemini_continuation(
    client: &crate::relay::EgressClient,
    call: &GeminiCall<'_>,
    body: &Value,
    token: &str,
) -> Result<(reqwest::Response, bool), LaneError> {
    let (send_body, stream) = native_request_body(call, body)?;
    send_native(
        client,
        call,
        body,
        &inject_continuation_token(&send_body, token),
        stream,
    )
    .await
}

fn contains_thought_signature_error(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    text.contains("thought signature") || text.contains("Thought signature")
}

async fn send_native(
    client: &crate::relay::EgressClient,
    call: &GeminiCall<'_>,
    openai_body: &Value,
    send_body: &[u8],
    stream: bool,
) -> Result<(reqwest::Response, bool), LaneError> {
    let lane = Lane {
        client,
        call,
        url: request_url(call, stream)?,
        headers: request_headers(call, stream)?,
    };
    // Antigravity lane: bound 429 re-sends, and answer an identical re-send of a refused request
    // locally (zero upstream calls).
    let antigravity_lane = !call.project_id.is_empty() && !call.cli;
    let mut budget = Budget::new(call.max_429_attempts);
    if antigravity_lane
        && let Some(body) = antigravity429::refusal_replay(call.connection_id, send_body)
    {
        return Err(LaneError::Upstream(UpstreamFailure {
            status: 400,
            body: Bytes::from(body),
            headers: HeaderMap::new(),
            local: true,
        }));
    }

    let response = match lane.post(send_body).await {
        Err(LaneError::Transient(message)) => {
            return Err(LaneError::Transient(format!(
                "ForwardGemini antigravity transport: {message}"
            )));
        }
        other => other?,
    };
    if response.status() == 200 {
        return Ok((response, stream));
    }

    let mut failure = lane.failure(response).await?;
    if failure.status == 429 && antigravity_lane {
        // Every upstream 429 spends the request's budget; a bare one is remembered so the
        // identical re-send is answered locally instead of reaching Google again.
        let retry_allowed = budget.spend();
        if antigravity429::is_bare_resource_exhausted(&failure.body) {
            antigravity429::remember_bare_refusal(call.connection_id, send_body, &failure.headers);
            if retry_allowed
                && let Some(rewrapped) = moved_system_instruction_body(call, openai_body)
            {
                tracing::warn!(
                    model = call.model,
                    "retrying with systemInstruction moved to contents[0]"
                );
                if let Ok(retry) = lane.post(&rewrapped).await {
                    if retry.status() == 200 {
                        return Ok((retry, stream));
                    }
                    let retried = lane.failure(retry).await?;
                    // The re-send's own bare 429 is remembered too, so a client that repeats it hits
                    // the local block with a doubled wait.
                    if retried.status == 429
                        && antigravity429::is_bare_resource_exhausted(&retried.body)
                    {
                        antigravity429::remember_bare_refusal(
                            call.connection_id,
                            &rewrapped,
                            &retried.headers,
                        );
                    }
                    tracing::warn!(
                        status = retried.status,
                        "retry with moved systemInstruction also failed"
                    );
                    // The original 429 goes back so the combo loop can rotate.
                    return Err(LaneError::Upstream(failure));
                }
            }
        }
    }
    if failure.status == 400 {
        let preview = &send_body[..send_body.len().min(8000)];
        tracing::warn!(model = call.model, bytes = send_body.len(), preview = %String::from_utf8_lossy(preview), "upstream 400 request");
    }
    if contains_thought_signature_error(&failure.body)
        && let Some(retried) = retry_without_bad_signatures(&lane, send_body).await?
    {
        match retried {
            Ok(response) => return Ok((response, stream)),
            Err(next) => failure = next,
        }
    }
    Err(LaneError::Upstream(failure))
}

/// The re-translated body with the system instruction folded into `contents[0]`, re-wrapped for
/// Antigravity. `None` when any step does not apply.
fn moved_system_instruction_body(call: &GeminiCall<'_>, openai_body: &Value) -> Option<Vec<u8>> {
    let context = gemini::GeminiContext {
        stores: &GEMINI_STORES,
        caps: &gemini::ProviderCaps,
        thinking: &gemini::ProviderThinkingPlanner,
        session_id: call.session_id,
        api_key_id: call.api_key_id,
    };
    let translated = gemini::translate_openai_to_gemini(openai_body, &context).ok()?;
    let moved = ag::image::move_system_instruction_to_contents(&translated)?;
    serde_json::to_vec(&ag::wrap_for_antigravity(
        &moved,
        call.project_id,
        call.model,
        call.session_id,
    ))
    .ok()
}

/// Go's thought-signature fallbacks: first replace every signature with the known-valid default,
/// then (when that still complains) strip them. `Ok(None)`: nothing to retry.
async fn retry_without_bad_signatures(
    lane: &Lane<'_>,
    send_body: &[u8],
) -> Result<Option<Result<reqwest::Response, UpstreamFailure>>, LaneError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(send_body) else {
        return Ok(None);
    };
    replace_thought_signatures(&mut value, DEFAULT_THINKING_SIGNATURE);
    let replaced = serde_json::to_vec(&value).map_err(Error::from)?;
    if replaced == send_body {
        return Ok(None);
    }
    tracing::warn!(
        model = lane.call.model,
        "retrying with default thoughtSignature"
    );
    let Ok(response) = lane.post(&replaced).await else {
        return Ok(None);
    };
    if response.status() == 200 {
        GEMINI_STORES.purge_session(lane.call.session_id);
        return Ok(Some(Ok(response)));
    }
    let failure = lane.failure(response).await?;
    if contains_thought_signature_error(&failure.body) {
        let mut stripped = value;
        ag::image::strip_thought_signatures(&mut stripped);
        let stripped = serde_json::to_vec(&stripped).map_err(Error::from)?;
        if stripped != replaced {
            tracing::warn!(model = lane.call.model, "retrying without thoughtSignature");
            if let Ok(response) = lane.post(&stripped).await {
                if response.status() == 200 {
                    GEMINI_STORES.purge_session(lane.call.session_id);
                    return Ok(Some(Ok(response)));
                }
                return Ok(Some(Err(lane.failure(response).await?)));
            }
        }
    }
    Ok(Some(Err(failure)))
}

/// The Cloud Code project the connection resolved: only the Antigravity and Gemini CLI providers
/// ride the envelope lane, and only once a project id is known.
pub(crate) fn project_id(req: &crate::ExecRequest) -> Option<String> {
    matches!(req.provider.as_str(), "antigravity" | "gemini-cli")
        .then(|| req.conn_data.get("projectId")?.as_str())
        .flatten()
        .map(str::trim)
        .filter(|project| !project.is_empty())
        .map(str::to_owned)
}

pub(crate) enum Outcome {
    /// A 200 response and whether it still streams (an image request never does).
    Response(reqwest::Response, bool),
    Failure(UpstreamFailure),
}

/// The conversation namespace of the envelope lane: the connection stands in for a client that sent
/// no session. The request translator reads signatures under it, so the response translator must
/// write them under the same one or a tool-call replay never finds what the last turn stored.
pub(crate) fn lane_session(req: &crate::ExecRequest) -> &str {
    if req.session_id.is_empty() {
        &req.connection_id
    } else {
        &req.session_id
    }
}

/// Run one executor request down the envelope lane; `body` is the OpenAI chat request.
pub(crate) async fn run(
    client: &crate::relay::EgressClient,
    req: &crate::ExecRequest,
    project: &str,
    body: &Value,
) -> busbar_core::Result<Outcome> {
    let call = GeminiCall {
        base_url: &req.upstream.url,
        cli: req.upstream.format == busbar_providers::registry::ProviderFormat::GeminiCli,
        api_key: &req.credential,
        stream: req.stream,
        project_id: project,
        model: &req.model,
        api_key_id: &req.api_key_id,
        // The connection stands in for a client that sent no session header.
        session_id: if req.session_id.is_empty() {
            &req.connection_id
        } else {
            &req.session_id
        },
        connection_id: &req.connection_id,
        header_overrides: &req.upstream.headers,
        max_429_attempts: antigravity429::attempt_budget(),
        header_timeout: crate::pool::response_header_timeout(),
        safety: safety_requested(&req.conn_data),
    };
    match forward_gemini(client, &call, body).await {
        Ok((response, stream)) => Ok(Outcome::Response(response, stream)),
        Err(LaneError::Upstream(failure)) => Ok(Outcome::Failure(failure)),
        Err(LaneError::Transient(message)) => Err(Error::Upstream {
            status: 502,
            body: message,
        }),
        Err(LaneError::Failed(error)) => Err(error),
    }
}

/// Unwraps the Cloud Code `{"response": {...}}` envelope of one stream frame.
pub(crate) fn unwrap_event(mut event: busbar_core::sse::SseEvent) -> busbar_core::sse::SseEvent {
    if let Ok(value) = serde_json::from_str::<Value>(&event.data)
        && value.get("response").is_some()
    {
        event.data = ag::unwrap_antigravity_response(&value).to_string();
    }
    event
}
