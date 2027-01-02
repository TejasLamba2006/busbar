//! One usage row, one request-log entry and one cost per media, search, fetch, rerank and System
//! One call, written by the same logger chat uses. Lanes only say which account they dialled.

use std::{
    future::Future,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use axum::{
    body::{Body, Bytes, HttpBody, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::Response,
};
use busbar_chat::usage_log::{LogContext, STATUS_CLIENT_CLOSED_REQUEST, UsageLogInfo};
use busbar_db::{
    repo::{ApiKey, ProviderConnection},
    usage::{UsageBundleWrite, UsageHistoryWrite},
};
use serde_json::{Value, json};

use crate::ApiState;

/// The account the running call is dialling; the last one noted served (or failed) it.
#[derive(Default)]
struct Served {
    provider: String,
    model: String,
    connection_id: String,
}

tokio::task_local! {
    static SERVED: Arc<Mutex<Served>>;
}

/// The provider and model a lane resolved.
pub(crate) fn note_target(provider: &str, model: &str) {
    let _ = SERVED.try_with(|served| {
        let mut served = served.lock().unwrap_or_else(PoisonError::into_inner);
        provider.clone_into(&mut served.provider);
        model.clone_into(&mut served.model);
        served.connection_id.clear();
    });
}

/// The account about to be dialled.
pub(crate) fn note_connection(connection: &ProviderConnection) {
    let _ = SERVED.try_with(|served| {
        let mut served = served.lock().unwrap_or_else(PoisonError::into_inner);
        connection.provider.clone_into(&mut served.provider);
        connection.id.clone_into(&mut served.connection_id);
    });
}

/// The kind of a metered route (path without `/v1`); `None` for every other route.
fn kind_of(path: &str) -> Option<&'static str> {
    Some(match path {
        "/embeddings" | "/multimodal-embeddings" => "embedding",
        "/rerank" => "rerank",
        "/systemone" => "systemone",
        "/search" => "webSearch",
        "/scrape" | "/web/fetch" => "webFetch",
        "/images/generations" | "/images/edits" => "image",
        "/audio/speech" => "tts",
        "/audio/transcriptions" | "/audio/translations" => "stt",
        "/audio/music" | "/audio/sound-generation" => "sound",
        "/videos/generations" | "/videos/edits" | "/videos/extensions" => "video",
        _ => return None,
    })
}

/// Records every metered call on the engine routes. Mount it inside authentication and the key
/// limits, so a refused call records nothing and a replayed one is not counted again.
pub async fn meter(State(state): State<ApiState>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let bare = path.strip_prefix("/v1").filter(|rest| rest.starts_with('/')).unwrap_or(path);
    let Some(kind) = (request.method() == Method::POST).then(|| kind_of(bare)).flatten() else {
        return next.run(request).await;
    };
    let endpoint = format!("/v1{bare}");
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, usize::MAX).await else {
        return super::forward::error(StatusCode::BAD_REQUEST, "failed to read request body");
    };
    let key = parts.extensions.get::<busbar_auth::AuthenticatedApiKey>().map(|key| key.0.clone());
    let headers = parts.headers.clone();
    let request = Request::from_parts(parts, Body::from(body.clone()));
    record(&state, key.as_ref(), &headers, endpoint, kind, &body, next.run(request)).await
}

/// Runs `call` and records it once, including a caller that gives up on it.
pub(crate) async fn record(
    state: &ApiState,
    key: Option<&ApiKey>,
    headers: &HeaderMap,
    endpoint: String,
    kind: &'static str,
    body: &Bytes,
    call: impl Future<Output = Response>,
) -> Response {
    let served = Arc::new(Mutex::new(Served::default()));
    let mut pending = Pending {
        state,
        key,
        headers,
        endpoint,
        kind,
        body,
        served: served.clone(),
        started: Instant::now(),
        open: true,
    };
    let response = SERVED.scope(served, call).await;
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    // Only a JSON answer can report tokens, and an error answer carries the message; audio,
    // video and event streams pass through untouched.
    if !status.is_success() || content_type.starts_with("application/json") {
        let (parts, body) = response.into_parts();
        return match to_bytes(body, usize::MAX).await {
            Ok(bytes) => {
                pending.settle(Some((status, &content_type, &bytes, None)));
                Response::from_parts(parts, Body::from(bytes))
            }
            Err(_) => {
                let failed = super::forward::error(StatusCode::BAD_GATEWAY, "upstream response read failed");
                pending.settle(Some((failed.status(), "", b"upstream response read failed", None)));
                failed
            }
        };
    }
    let size = response.body().size_hint().exact();
    pending.settle(Some((status, &content_type, &[], size)));
    response
}

/// The row of a live stream, which outlives its request: written once, when the stream is refused
/// or ends. Dropped unsettled, it counts as a caller that went away.
pub(crate) struct LiveRow {
    state: ApiState,
    key: Option<ApiKey>,
    headers: HeaderMap,
    endpoint: &'static str,
    kind: &'static str,
    body: Bytes,
    served: Served,
    started: Instant,
    open: bool,
}

impl LiveRow {
    pub(crate) fn new(
        state: ApiState,
        key: Option<ApiKey>,
        headers: HeaderMap,
        endpoint: &'static str,
        kind: &'static str,
        requested: &str,
    ) -> Self {
        let body = Bytes::from(json!({"model": requested}).to_string());
        Self { state, key, headers, endpoint, kind, body, served: Served::default(), started: Instant::now(), open: true }
    }

    pub(crate) fn target(&mut self, provider: &str, model: &str) {
        provider.clone_into(&mut self.served.provider);
        model.clone_into(&mut self.served.model);
    }

    pub(crate) fn connection(&mut self, id: &str) {
        id.clone_into(&mut self.served.connection_id);
    }

    /// Records a stream refused before the upgrade and hands the answer back.
    pub(crate) async fn refuse(mut self, response: Response) -> Response {
        let status = response.status();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 64 * 1024).await.unwrap_or_default();
        self.settle(Some((status, "application/json", &bytes, None)));
        Response::from_parts(parts, Body::from(bytes))
    }

    pub(crate) fn succeeded(mut self, summary: &Value) {
        let summary = summary.to_string();
        self.settle(Some((StatusCode::OK, "application/json", summary.as_bytes(), None)));
    }

    pub(crate) fn failed(mut self, status: StatusCode, message: &str) {
        self.settle(Some((status, "text/plain", message.as_bytes(), None)));
    }

    pub(crate) fn canceled(mut self) {
        self.settle(None);
    }

    fn settle(&mut self, answer: Option<Answer<'_>>) {
        self.open = false;
        Pending {
            state: &self.state,
            key: self.key.as_ref(),
            headers: &self.headers,
            endpoint: self.endpoint.to_owned(),
            kind: self.kind,
            body: &self.body,
            served: Arc::new(Mutex::new(std::mem::take(&mut self.served))),
            started: self.started,
            open: true,
        }
        .settle(answer);
    }
}

impl Drop for LiveRow {
    fn drop(&mut self) {
        if self.open {
            self.settle(None);
        }
    }
}

/// Status, content type, buffered body and the size of an unbuffered one.
type Answer<'a> = (StatusCode, &'a str, &'a [u8], Option<u64>);

struct Pending<'a> {
    state: &'a ApiState,
    key: Option<&'a ApiKey>,
    headers: &'a HeaderMap,
    endpoint: String,
    kind: &'static str,
    body: &'a Bytes,
    served: Arc<Mutex<Served>>,
    started: Instant,
    open: bool,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.open {
            self.settle(None);
        }
    }
}

impl Pending<'_> {
    /// Writes the call's row; `None` is a caller that went away before the answer.
    fn settle(&mut self, answer: Option<Answer<'_>>) {
        self.open = false;
        let chat = &self.state.chat;
        let latency_ms = i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX);
        let text = |name: &str| {
            self.headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
        };
        let content_type = text("content-type");
        let payload = serde_json::from_slice::<Value>(self.body).ok();
        let requested = super::forward::request_model(payload.as_ref(), self.body, content_type, self.kind)
            .unwrap_or_default()
            .to_owned();
        let mut served = std::mem::take(&mut *self.served.lock().unwrap_or_else(PoisonError::into_inner));
        // A lane with no account (or a refusal before one) is named by the model the caller sent.
        if served.provider.is_empty() || served.model.is_empty() {
            let target = busbar_chat::resolution::resolve_model_for_request(chat, &requested, &chat.request_memo());
            let (provider, model) = match target {
                Ok(target) if !target.provider.is_empty() => (target.provider, target.model),
                _ => (String::new(), requested.clone()),
            };
            if served.provider.is_empty() {
                served.provider = provider;
            }
            served.model = model;
        }
        let connection = (!served.connection_id.is_empty())
            .then(|| self.state.repo.get_provider_connection_by_id(&served.connection_id).ok().flatten())
            .flatten();
        let credential = connection
            .as_ref()
            .and_then(|connection| serde_json::from_str::<Value>(&connection.data).ok())
            .and_then(|data| {
                data.get("apiKey")
                    .or_else(|| data.get("accessToken"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        let settings = chat.settings().ok().map(Arc::new);
        let omit = |name: &str| matches!(text(name).trim().to_ascii_lowercase().as_str(), "true" | "1");
        let tags = self
            .key
            .and_then(|key| key.extra.get("defaultTag"))
            .map(|tag| busbar_chat::routing_tags::normalize_routing_tags(Some(&json!([tag]))).join(","))
            .unwrap_or_default();
        let logs = busbar_chat::usage_log::should_log_request_detail(
            settings.as_deref(),
            !answer.is_some_and(|(status, ..)| status.is_success()),
        );
        let ctx = LogContext {
            client_canceled: answer.is_none(),
            omit_request: omit("helicone-omit-request"),
            omit_response: omit("helicone-omit-response"),
            caller_key: self.key.map(|key| key.key.clone()).unwrap_or_default(),
            key_id: self.key.map(|key| key.id.clone()).unwrap_or_default(),
            run_tag: text("x-omniroute-session-id").to_owned(),
            requested_model: requested.clone(),
            tags,
            settings,
            media_preview: Some(if logs { preview_request(content_type, payload, self.body) } else { String::new() }),
            ..LogContext::default()
        };
        let info = UsageLogInfo {
            provider: served.provider,
            model: served.model,
            connection_id: served.connection_id,
            conn_name: connection.as_ref().and_then(|c| c.name.clone()).unwrap_or_default(),
            conn_email: connection.as_ref().and_then(|c| c.email.clone()).unwrap_or_default(),
            api_key: credential,
            endpoint: std::mem::take(&mut self.endpoint),
            requested_model: requested,
            started_at: Some(chrono::Utc::now() - chrono::Duration::milliseconds(latency_ms)),
            ..UsageLogInfo::default()
        };
        match answer {
            Some((status, content_type, bytes, size)) if status.is_success() => {
                let answered = serde_json::from_slice::<Value>(bytes).ok();
                let usage = answered.as_ref().map(reported_usage).unwrap_or_default();
                let preview = match answered {
                    Some(mut answered) if logs => {
                        scrub(&mut answered);
                        answered.to_string()
                    }
                    Some(_) => String::new(),
                    None => describe(content_type, size),
                };
                chat.log_usage(&ctx, &info, &usage, latency_ms, &[], &preview, 0);
            }
            answer => {
                let (status, message) = answer.map_or(
                    (STATUS_CLIENT_CLOSED_REQUEST, "client canceled request".into()),
                    |(status, _, bytes, _)| (status.as_u16(), String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]).into_owned()),
                );
                let error = busbar_core::Error::Upstream { status, body: message };
                let usage = busbar_core::Usage::default();
                chat.log_failure(&ctx, &info, &usage, &error, latency_ms, &[], "");
                // A failed chat turn keeps no history row; a media call is counted either way.
                chat.usage_writer.enqueue(UsageBundleWrite {
                    history: UsageHistoryWrite {
                        api_key: busbar_chat::usage_log::mask_api_key(&info.api_key),
                        client_key: if ctx.caller_key.is_empty() {
                            String::new()
                        } else {
                            busbar_chat::usage_log::mask_api_key(&ctx.caller_key)
                        },
                        meta: json!({"provider": info.provider, "model": info.model, "connectionId": info.connection_id, "ms": latency_ms}).to_string(),
                        provider: info.provider,
                        model: info.model,
                        connection_id: info.connection_id,
                        endpoint: info.endpoint,
                        status: if answer.is_none() { "canceled" } else { "error" }.into(),
                        tokens: "{}".into(),
                        session_tag: ctx.run_tag,
                        tags: ctx.tags,
                        api_key_id: ctx.key_id,
                        ..UsageHistoryWrite::default()
                    },
                    ..UsageBundleWrite::default()
                });
            }
        }
    }
}

/// The token counts an answer reports, in the OpenAI, Responses, Gemini or Cohere spelling.
fn reported_usage(answer: &Value) -> busbar_core::Usage {
    let at = |paths: &[&str]| paths.iter().find_map(|path| answer.pointer(path).and_then(Value::as_u64));
    let completion = at(&["/usage/completion_tokens", "/usage/output_tokens", "/usageMetadata/candidatesTokenCount", "/meta/billed_units/output_tokens"])
        .unwrap_or(0);
    // Rerankers report only a total: it is all input.
    let prompt = at(&["/usage/prompt_tokens", "/usage/input_tokens", "/usageMetadata/promptTokenCount", "/meta/billed_units/input_tokens"])
        .unwrap_or_else(|| at(&["/usage/total_tokens"]).unwrap_or(0).saturating_sub(completion));
    let mut usage = busbar_core::Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        cached_tokens: at(&["/usage/prompt_tokens_details/cached_tokens", "/usage/input_tokens_details/cached_tokens"]).unwrap_or(0),
        reasoning_tokens: at(&["/usage/completion_tokens_details/reasoning_tokens", "/usage/output_tokens_details/reasoning_tokens"]).unwrap_or(0),
        ..busbar_core::Usage::default()
    };
    match at(&["/usageMetadata/thoughtsTokenCount"]) {
        Some(thoughts) => usage.add_thoughts(thoughts, at(&["/usageMetadata/totalTokenCount"])),
        None => usage.include_reasoning(at(&["/usage/total_tokens"])),
    }
    usage
}

/// What stands in the log for a body that is not text.
fn describe(content_type: &str, size: Option<u64>) -> String {
    let kind = content_type.split(';').next().filter(|kind| !kind.is_empty()).unwrap_or("unknown type");
    match size {
        Some(size) => format!("[{kind}, {size} bytes]"),
        None => format!("[{kind}, streamed]"),
    }
}

/// The request-log preview of a request: its JSON or form fields, with binary content replaced by
/// sizes and types.
fn preview_request(content_type: &str, payload: Option<Value>, body: &[u8]) -> String {
    if let Some(mut payload) = payload {
        scrub(&mut payload);
        return payload.to_string();
    }
    let boundary = content_type
        .split_once("boundary=")
        .map(|(_, rest)| rest.split(';').next().unwrap_or(rest).trim_matches('"'));
    let Some(boundary) = boundary.filter(|boundary| !boundary.is_empty()) else {
        return describe(content_type, Some(body.len() as u64));
    };
    let delimiter = format!("--{boundary}");
    let finder = |haystack: &[u8], needle: &[u8]| haystack.windows(needle.len()).position(|w| w == needle);
    let mut fields = Vec::new();
    let mut rest = body;
    while let Some(start) = finder(rest, delimiter.as_bytes()) {
        rest = &rest[start + delimiter.len()..];
        let Some(headers_end) = finder(rest, b"\r\n\r\n") else {
            break;
        };
        let headers = String::from_utf8_lossy(&rest[..headers_end]);
        rest = &rest[headers_end + 4..];
        let end = finder(rest, delimiter.as_bytes()).unwrap_or(rest.len());
        let value = rest[..end].strip_suffix(b"\r\n").unwrap_or(&rest[..end]);
        let quoted = |name: &str| {
            headers
                .split([';', '\r', '\n'])
                .find_map(|part| part.trim().strip_prefix(name)?.strip_prefix("=\""))
                .map(|value| value.trim_end_matches('"'))
        };
        let name = quoted("name").unwrap_or("field");
        fields.push(match quoted("filename") {
            Some(file) => {
                let kind = headers
                    .lines()
                    .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-type:").map(|k| k.trim().to_owned()))
                    .unwrap_or_default();
                format!("{name}: file {file} {}", describe(&kind, Some(value.len() as u64)))
            }
            None => {
                let mut value = Value::String(String::from_utf8_lossy(value).into_owned());
                scrub(&mut value);
                format!("{name}={}", value.as_str().unwrap_or_default())
            }
        });
    }
    fields.join("; ")
}

/// Replaces data URLs, base64 and long number lists with their size and type.
fn scrub(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let Some(rest) = text.strip_prefix("data:") {
                let (kind, data) = rest.split_once(',').unwrap_or(("", rest));
                let kind = kind.split(';').next().unwrap_or_default();
                *text = format!("[data:{kind}, {} bytes]", data.len() * 3 / 4);
            } else if text.len() >= 128
                && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"+/=-_\r\n".contains(&byte))
            {
                *text = format!("[base64, {} bytes]", text.len() * 3 / 4);
            }
        }
        Value::Array(items) if items.len() > 16 && items.iter().all(Value::is_number) => {
            *value = Value::String(format!("[{} numbers]", items.len()));
        }
        Value::Array(items) => items.iter_mut().for_each(scrub),
        Value::Object(fields) => fields.values_mut().for_each(scrub),
        _ => {}
    }
}
