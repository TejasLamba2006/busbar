//! Qoder executor (Go `qoder_forward.go`, `qoder_attempt.go`).
//!
//! The client's OpenAI body is not forwarded: it is rewritten into Qoder's own payload,
//! WAF-encoded, and COSY-signed — in that order, because the signature covers the encoded
//! bytes. Qoder only ever streams, so a non-streaming request is folded back afterwards.

use std::{
    cell::Cell,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue};
use busbar_core::{ClientFormat, Error, Result, sse::SseParser};
use busbar_translator::{StreamTranslator, claude, responses, shared::sanitize::own_schema_tools};
use serde_json::Value;

use super::{
    qoder_catalog,
    qoder_cosy::{self, QoderCosyCreds},
    qoder_credentials::{self, ClientDoer, Doer, QoderError, upstream_error},
    qoder_encoding, qoder_endpoints,
    qoder_endpoints::Region,
    qoder_queue::{self, QueueInfo},
    qoder_queue_status::{self, Peek, StatusQuery},
    qoder_request::{self, BuiltChat},
    qoder_sse,
};
use crate::{
    ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, shared_http_pool,
};

/// Go `qoderSilentTimeoutDefault`: how long an attempt may go without its first SSE event.
/// Qoder answers its queue signals on the first frame, so a call that sends headers (or nothing)
/// and then holds the body open is parked, not slow.
const SILENT_TIMEOUT_DEFAULT: Duration = Duration::from_secs(120);
/// Go `maxQoderSSEBytes`: Qoder streams whatever `stream` says, so a non-streaming request
/// still holds the stream in memory; the cap keeps an endless upstream from growing the heap.
const MAX_SSE_BYTES: usize = 10 << 20;

thread_local! {
    /// Go `qoderSilentTimeout`: the seam tests shorten (a current-thread runtime keeps the
    /// override on the test's own thread).
    static SILENT_TIMEOUT: Cell<Option<Duration>> = const { Cell::new(None) };
}

fn silent_timeout() -> Duration {
    SILENT_TIMEOUT
        .with(Cell::get)
        .unwrap_or(SILENT_TIMEOUT_DEFAULT)
}

#[cfg(test)]
pub(crate) struct SilentTimeoutGuard;

#[cfg(test)]
impl Drop for SilentTimeoutGuard {
    fn drop(&mut self) {
        SILENT_TIMEOUT.with(|cell| cell.set(None));
    }
}

#[cfg(test)]
pub(crate) fn set_silent_timeout(timeout: Duration) -> SilentTimeoutGuard {
    SILENT_TIMEOUT.with(|cell| cell.set(Some(timeout)));
    SilentTimeoutGuard
}

pub struct QoderExecutor;

#[async_trait]
impl Executor for QoderExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        forward(req, None).await
    }
}

/// The client's body as an OpenAI chat request: Qoder's payload is built from that shape.
fn chat_body(req: &ExecRequest) -> Result<Value> {
    let mut body = match req.client_format {
        ClientFormat::Claude => {
            claude::translate_claude_to_openai_request_for(&req.body, &req.provider, &req.model)
        }
        ClientFormat::Responses => {
            let converted = responses::responses_to_chat_request(&serde_json::to_vec(&req.body)?)?;
            serde_json::from_slice(&converted.body)?
        }
        _ => req.body.clone(),
    };
    if body
        .get("model")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        body["model"] = Value::String(req.model.clone());
    }
    Ok(body)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

/// The caller's deadline, as Go's `ctx.Deadline`.
async fn with_deadline<T>(
    deadline: Option<tokio::time::Instant>,
    future: impl Future<Output = T>,
) -> Option<T> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, future).await.ok(),
        None => Some(future.await),
    }
}

fn queued_timeout(model_key: &str, info: Option<&QueueInfo>, waited: Duration) -> QoderError {
    let queue_type = info
        .map(|info| info.queue_type.as_str())
        .filter(|queue_type| !queue_type.is_empty())
        .unwrap_or("?");
    upstream_error(
        503,
        &format!(
            "qoder model {model_key:?} is still queued after {}s (queueType={queue_type}); retry shortly",
            waited.as_secs()
        ),
    )
}

/// Go `qoderFirstFrameError`: raises a refusal Qoder put on the very first SSE frame as the HTTP
/// error it already is — 403 for a billing block (read as insufficient_quota), the envelope's
/// own status when it is a 4xx/5xx, and 502 for anything else.
fn first_frame_error(envelope: &qoder_queue_status::Envelope) -> QoderError {
    let inner = qoder_queue_status::envelope_body(envelope.body.as_ref());
    if qoder_sse::is_billing_block(&inner) {
        return upstream_error(403, &inner);
    }
    let status = u16::try_from(envelope.status_code_value)
        .ok()
        .filter(|status| (400..=599).contains(status))
        .unwrap_or(502);
    let message = if inner.is_empty() {
        format!("upstream status {status}")
    } else {
        inner
    };
    upstream_error(status, &message)
}

type RawStream =
    std::pin::Pin<Box<dyn futures::Stream<Item = std::result::Result<Bytes, String>> + Send>>;

/// A held queue lease is released best-effort when the request ends, however it ends.
struct LeaseGuard {
    doer: Arc<ClientDoer>,
    target: String,
    creds: QoderCosyCreds,
    request_set_id: String,
    model_key: String,
    began: Instant,
    armed: bool,
}

impl LeaseGuard {
    async fn finish(mut self) {
        self.armed = false;
        qoder_queue_status::queue_finish(
            &*self.doer,
            &self.target,
            &self.creds,
            &self.request_set_id,
            &self.model_key,
            self.began,
        )
        .await;
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (doer, target, creds) = (self.doer.clone(), self.target.clone(), self.creds.clone());
        let (request_set_id, model_key, began) = (
            self.request_set_id.clone(),
            self.model_key.clone(),
            self.began,
        );
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                qoder_queue_status::queue_finish(
                    &*doer,
                    &target,
                    &creds,
                    &request_set_id,
                    &model_key,
                    began,
                )
                .await;
            });
        }
    }
}

struct Opened {
    status: u16,
    headers: HeaderMap,
    peek: Peek,
    peek_error: Option<String>,
    rest: RawStream,
}

enum Attempt {
    Stream(Opened),
    /// A non-2xx HTTP answer from the endpoint itself, passed through.
    Http(u16, HeaderMap, Bytes),
    Queued(QueueInfo),
}

/// Go `sendAttempt` + `runQoderAttempt`: one signed attempt, then the first-frame peek. The
/// watchdog covers the whole first-event window: a call that hangs on headers and one that sends
/// headers then holds the body open look the same from here, and dropping the future closes the
/// connection.
async fn run_attempt(
    client: &impl crate::relay::Dial,
    target: &str,
    built: &BuiltChat,
    creds: &QoderCosyCreds,
    site: &str,
    deadline: Option<tokio::time::Instant>,
) -> std::result::Result<Attempt, QoderError> {
    let silent = silent_timeout();
    let attempt = async {
        // COSY signs the encoded body, so every attempt needs a fresh signature: replaying one
        // reuses its requestId and upstream answers 403/code 103.
        let plain = serde_json::to_vec(&built.payload)
            .map_err(|error| QoderError::Other(format!("ForwardQoder marshal payload: {error}")))?;
        let encoded = qoder_encoding::encode_body(&plain);
        let mut headers = qoder_cosy::build_cosy_headers(&encoded, target, creds, None)
            .map_err(|error| QoderError::Other(format!("build Qoder COSY headers: {error}")))?;
        qoder_cosy::apply_chat_headers(&mut headers, &built.qoder_key, &built.model_config);
        let mut header_map = HeaderMap::new();
        for (name, value) in &headers {
            header_map.insert(
                HeaderName::from_bytes(name.as_bytes())
                    .map_err(|error| QoderError::Other(error.to_string()))?,
                HeaderValue::from_str(value)
                    .map_err(|error| QoderError::Other(error.to_string()))?,
            );
        }
        let response = client
            .post(target)
            .headers(header_map)
            .body(encoded)
            .send()
            .await
            .map_err(|error| QoderError::Other(format!("ForwardQoder: {error}")))?;
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        if !(200..300).contains(&status) {
            let body = response
                .bytes()
                .await
                .map_err(|error| QoderError::Other(error.to_string()))?;
            return Ok(Attempt::Http(status, response_headers, body));
        }
        let mut rest: RawStream = Box::pin(
            response
                .bytes_stream()
                .map(|chunk| chunk.map_err(|error| error.to_string())),
        );
        let mut peek = Peek::default();
        let peek_error = qoder_queue_status::peek_first_frame(&mut rest, &mut peek)
            .await
            .err();
        if peek_error.is_none()
            && let Some(envelope) = peek
                .envelope
                .as_ref()
                .filter(|envelope| envelope.status_code_value != 200)
        {
            return match qoder_queue_status::queue_info_from_envelope(envelope.body.as_ref()) {
                Some(info) => Ok(Attempt::Queued(info)),
                // A first-frame refusal that is not a queue signal is the upstream error itself
                // — a billing block or a hard failure, carrying no completion bytes.
                None => Err(first_frame_error(envelope)),
            };
        }
        Ok(Attempt::Stream(Opened {
            status,
            headers: response_headers,
            peek,
            peek_error,
            rest,
        }))
    };
    let Some(outcome) = with_deadline(deadline, tokio::time::timeout(silent, attempt)).await else {
        return Err(QoderError::Other("context deadline exceeded".into()));
    };
    match outcome {
        Ok(result) => result,
        Err(_) => Err(upstream_error(
            504,
            &format!(
                "{site} sent nothing for {}s after the request (no first event); the call was dropped",
                silent.as_secs_f64().round() as u64
            ),
        )),
    }
}

/// The rewound stream: the peeked head, then the rest, unwrapped from Qoder's envelopes and
/// coalesced into plain OpenAI SSE. The peek consumed the head, so it is handed back instead of
/// re-sent: one upstream call per attempt.
fn rewound_stream(
    opened: Opened,
    model: String,
) -> impl futures::Stream<Item = std::result::Result<Bytes, String>> + Send {
    let Opened {
        peek,
        peek_error,
        rest,
        ..
    } = opened;
    async_stream::stream! {
        let mut coalescer = qoder_sse::Coalescer::new(&model);
        let mut pending = peek.consumed;
        let mut rest = rest;
        let mut failure = peek_error;
        loop {
            while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = pending.drain(..=newline).collect();
                coalescer.handle_line(&String::from_utf8_lossy(&line));
                let out = coalescer.take_output();
                if !out.is_empty() {
                    yield Ok(Bytes::from(out));
                }
                if coalescer.done() {
                    return;
                }
            }
            if failure.is_some() {
                break;
            }
            match rest.next().await {
                None => break,
                Some(Ok(chunk)) => pending.extend_from_slice(&chunk),
                Some(Err(error)) => failure = Some(format!("qoder sse read: {error}")),
            }
        }
        if let Some(error) = failure {
            yield Err(error);
            return;
        }
        if !pending.is_empty() {
            coalescer.handle_line(&String::from_utf8_lossy(&pending));
        }
        coalescer.flush();
        let out = coalescer.take_output();
        if !out.is_empty() {
            yield Ok(Bytes::from(out));
        }
    }
}

/// Folds the rewound chat SSE into a stream in the client's format, recording usage and TTFT.
fn client_stream(
    chat: impl futures::Stream<Item = std::result::Result<Bytes, String>> + Send + 'static,
    req: &ExecRequest,
    metrics: Arc<ExecMetrics>,
    lease: Option<LeaseGuard>,
) -> ByteStream {
    let mut convert: Option<Box<dyn StreamTranslator>> = match req.client_format {
        ClientFormat::Claude => Some(Box::new(
            claude::OpenAiToClaudeStream::new().with_own_schema_tools(own_schema_tools(&req.body)),
        )),
        ClientFormat::Responses => Some(Box::new(responses::ResponsesTranslator::default())),
        _ => None,
    };
    let started = req.started;
    Box::pin(async_stream::try_stream! {
        let _lease = lease;
        let mut chat = Box::pin(chat);
        let mut parser = SseParser::new();
        let mut saw_content = false;
        while let Some(chunk) = chat.next().await {
            let chunk = chunk.map_err(Error::Transport)?;
            for event in parser.push(&chunk) {
                if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                    if !saw_content && value.pointer("/choices/0/delta/content").and_then(Value::as_str).is_some_and(|text| !text.is_empty()) {
                        metrics.mark_ttft(started);
                        saw_content = true;
                    }
                    if let Some(usage) = value.get("usage") {
                        metrics.set_usage(claude::parse_openai_usage(usage));
                    }
                }
                match convert.as_mut() {
                    Some(translator) => {
                        for out in translator.feed(event) { yield out.encode(); }
                        if let Some(usage) = translator.usage() { metrics.set_usage(usage); }
                    }
                    None => yield event.encode(),
                }
            }
        }
        for event in parser.finish() {
            match convert.as_mut() {
                Some(translator) => for out in translator.feed(event) { yield out.encode(); },
                None => yield event.encode(),
            }
        }
        if let Some(translator) = convert.as_mut() {
            for out in translator.finish() { yield out.encode(); }
        }
    })
}

/// Go `qoderNonStream`: answers a `stream:false` request. The step before folding exists
/// because Qoder reports failures *inside* the stream, and folding alone would turn a real
/// upstream error into a successful empty completion (issue #41).
async fn non_stream(
    chat: impl futures::Stream<Item = std::result::Result<Bytes, String>> + Send,
    req: &ExecRequest,
    metrics: &ExecMetrics,
) -> std::result::Result<Value, QoderError> {
    let mut chat = Box::pin(chat);
    let mut body = Vec::new();
    while let Some(chunk) = chat.next().await {
        let chunk = chunk
            .map_err(|error| QoderError::Other(format!("ForwardQoder read response: {error}")))?;
        body.extend_from_slice(&chunk);
        if body.len() >= MAX_SSE_BYTES {
            body.truncate(MAX_SSE_BYTES);
            break;
        }
    }
    let text = String::from_utf8_lossy(&body);
    // The envelope is already unwrapped, so a failure arrives as an error chunk the rewriter marked.
    if let Some(error) = qoder_sse::rewound_stream_error(&text) {
        return Err(error);
    }
    let Some(folded) = super::codebuddy::sse_to_openai_json(&body) else {
        return Err(QoderError::Upstream {
            status: 502,
            body: "upstream event stream carried no completion chunk".into(),
        });
    };
    if let Some(usage) = folded.get("usage") {
        metrics.set_usage(claude::parse_openai_usage(usage));
    }
    let _ = req;
    Ok(folded)
}

/// Go `ForwardQoder`. `deadline` is the caller's deadline (Go's `ctx.Deadline`): a queue window
/// that cannot fit before it is refused at once instead of slept through.
pub(crate) async fn forward(
    req: ExecRequest,
    deadline: Option<tokio::time::Instant>,
) -> Result<ExecResponse> {
    let metrics = Arc::new(ExecMetrics::default());
    let configured = req
        .conn_data
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            req.upstream
                .url
                .strip_suffix("?FetchKeys=llm_model_result&AgentId=agent_common&Encode=1")
                .map(str::to_owned)
                .or_else(|| Some(req.upstream.url.clone()))
        })
        .filter(|url| !url.trim().is_empty());
    let region = qoder_endpoints::region(&req.provider, configured.as_deref().unwrap_or_default());
    let site = if region == Region::Cn {
        "Qoder CN"
    } else {
        "Qoder"
    };
    let creds = qoder_cosy::credentials(&req);
    qoder_credentials::reject_missing_identity(&creds)?;
    let origin = req
        .conn_data
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let pool = shared_http_pool();
    let client_for = |target: String| {
        let pool = pool.clone();
        let proxy = req.proxy_url.clone();
        let conn_data = req.conn_data.clone();
        async move {
            pool.egress_client(proxy.as_deref(), "rustls", &target, &conn_data)
                .await
        }
    };
    let probe_target = qoder_endpoints::chat_url(region, &creds.auth_token, configured.as_deref());
    let doer = ClientDoer {
        client: client_for(probe_target.clone()).await?,
        origin: origin.clone(),
    };
    let creds = qoder_credentials::resolve(&doer, creds, region).await?;
    let target = qoder_endpoints::chat_url(region, &creds.auth_token, configured.as_deref());
    let doer = Arc::new(if target == probe_target {
        doer
    } else {
        ClientDoer {
            client: client_for(target.clone()).await?,
            origin: origin.clone(),
        }
    });
    let body = chat_body(&req)?;
    let model_key = qoder_request::request_model_key(&body)?;
    let model_config = qoder_catalog::model_config(&*doer, &creds, region, &model_key).await?;
    let uploader = qoder_attachments_uploader(&doer, &creds, region);
    let built = qoder_request::build_chat_request(
        &body,
        Some(&model_config),
        &creds,
        now_ms(),
        region,
        Some(&uploader),
    )
    .await?;

    // While a model is out of capacity the endpoint answers 10605/isQueued instead of a
    // completion. qodercli polls the queue-status endpoint (keyed by the request set id) and
    // replays once that reports `isQueued:false`, honouring the server's retryAfterSeconds.
    let max_wait = qoder_queue::queue_max_wait_ms();
    let began = Instant::now();
    let mut status_polls = true;
    let mut ready_replay_used = false;
    let mut lease: Option<LeaseGuard> = None;
    let request_set_id = built.payload_string("request_set_id").to_owned();
    loop {
        let attempt = run_attempt(&doer.client, &target, &built, &creds, site, deadline).await;
        let attempt = match attempt {
            Ok(attempt) => attempt,
            Err(error) => {
                if let Some(lease) = lease.take() {
                    lease.finish().await;
                }
                return Err(error.into());
            }
        };
        let info = match attempt {
            Attempt::Http(status, headers, body) => {
                if let Some(lease) = lease.take() {
                    lease.finish().await;
                }
                return Ok(ExecResponse {
                    status,
                    headers,
                    body: ExecBody::Buffered(body),
                    metrics,
                });
            }
            Attempt::Stream(opened) => {
                let (status, headers) = (opened.status, opened.headers.clone());
                let chat = rewound_stream(opened, built.qoder_key.clone());
                if req.stream {
                    let body =
                        ExecBody::Stream(client_stream(chat, &req, metrics.clone(), lease.take()));
                    return Ok(ExecResponse {
                        status,
                        headers,
                        body,
                        metrics,
                    });
                }
                let folded = non_stream(chat, &req, &metrics).await;
                if let Some(lease) = lease.take() {
                    lease.finish().await;
                }
                let value = folded?;
                let value = match req.client_format {
                    ClientFormat::Claude => {
                        claude::translate_openai_response_to_claude_for(&value, &own_schema_tools(&req.body))
                    }
                    ClientFormat::Responses => serde_json::from_slice(
                        &responses::chat_response_to_responses(&serde_json::to_vec(&value)?)?,
                    )?,
                    _ => value,
                };
                return Ok(ExecResponse {
                    status,
                    headers,
                    body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&value)?)),
                    metrics,
                });
            }
            Attempt::Queued(info) => info,
        };
        // Queued: the model is briefly out of capacity, so hold the request open and replay
        // rather than failing it as a billing block. The refused stream is not drained: Qoder
        // holds it open for the whole queue window, and draining would block for
        // retryAfterSeconds before the retry logic even runs.
        lease.get_or_insert_with(|| LeaseGuard {
            doer: doer.clone(),
            target: target.clone(),
            creds: creds.clone(),
            request_set_id: request_set_id.clone(),
            model_key: built.qoder_key.clone(),
            began,
            armed: true,
        });
        tracing::warn!(target: "qoder", status = %qoder_queue::queue_says_info(Some(&info)), "queue wait");
        let outcome = wait_for_queue(
            &*doer,
            &target,
            &creds,
            &built,
            &info,
            began,
            max_wait,
            deadline,
            &mut status_polls,
            &mut ready_replay_used,
        )
        .await;
        if let Err(error) = outcome {
            if let Some(lease) = lease.take() {
                lease.finish().await;
            }
            return Err(error.into());
        }
    }
}

/// Go's queue branch of `ForwardQoder`: budget check, status poll, sleep.
#[allow(clippy::too_many_arguments)]
async fn wait_for_queue(
    doer: &dyn Doer,
    target: &str,
    creds: &QoderCosyCreds,
    built: &BuiltChat,
    info: &QueueInfo,
    began: Instant,
    max_wait_ms: u64,
    deadline: Option<tokio::time::Instant>,
    status_polls: &mut bool,
    ready_replay_used: &mut bool,
) -> std::result::Result<(), QoderError> {
    let waited = began.elapsed();
    if waited >= Duration::from_millis(max_wait_ms) {
        return Err(queued_timeout(&built.qoder_key, Some(info), waited));
    }
    let mut delay_ms = qoder_queue::compute_queue_delay_ms(info, false);
    if *status_polls {
        let model_key = if info.model_key.is_empty() {
            built.qoder_key.as_str()
        } else {
            info.model_key.as_str()
        };
        let polled = qoder_queue_status::fetch_queue_status(
            doer,
            target,
            creds,
            &StatusQuery {
                model_key,
                queue_type: &info.queue_type,
                request_set_id: built.payload_string("request_set_id"),
                request_id: built.payload_string("request_id"),
                session_id: built.payload_string("session_id"),
            },
        )
        .await;
        match polled {
            None => {
                // No usable status endpoint: keep the timed-replay behaviour.
                *status_polls = false;
            }
            Some(polled) => {
                tracing::warn!(target: "qoder", status = %qoder_queue::queue_says_status(Some(&polled)), "queue status");
                if qoder_queue::queue_ready(Some(&polled)) {
                    // The status endpoint has been observed saying ready while the inference
                    // call is still refused: replay once on its word, then stop trusting it.
                    if *ready_replay_used {
                        *status_polls = false;
                    } else {
                        *ready_replay_used = true;
                        delay_ms = 0;
                    }
                } else {
                    delay_ms = qoder_queue::compute_queue_delay_ms(
                        &QueueInfo {
                            retry_after_sec: polled.retry_after_sec,
                            wait_time: polled.wait_time,
                            ..QueueInfo::default()
                        },
                        true,
                    );
                }
            }
        }
    }
    if delay_ms > 0 {
        // Sleep only when the queue can plausibly clear inside what the caller has left:
        // sleeping into a deadline the request cannot survive turns a 1s answer into a 45s one.
        if !qoder_queue::queue_fits_budget(deadline, delay_ms, began.elapsed(), max_wait_ms) {
            return Err(queued_timeout(
                &built.qoder_key,
                Some(info),
                began.elapsed(),
            ));
        }
        let sleep = tokio::time::sleep(Duration::from_millis(delay_ms));
        if with_deadline(deadline, sleep).await.is_none() {
            // The caller gave up while the model was still queued: answer with the queue state
            // instead of a bare "context canceled" that reads like a client hangup.
            return Err(queued_timeout(
                &built.qoder_key,
                Some(info),
                began.elapsed(),
            ));
        }
    }
    Ok(())
}

fn qoder_attachments_uploader<'a>(
    doer: &'a ClientDoer,
    creds: &'a QoderCosyCreds,
    region: Region,
) -> super::qoder_attachments::DefaultUploader<'a> {
    super::qoder_attachments::DefaultUploader {
        doer,
        creds,
        region,
    }
}
