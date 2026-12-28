//! Delivery of a DeepSeek-web answer: the live relay of an ordinary turn as OpenAI chunks, the
//! buffered collect, and the tool turn (which buffers the whole answer so a tool call's arguments
//! arrive whole, then answers with a call or the model's plain text).

use bytes::Bytes;
use futures::{Stream, StreamExt};
use busbar_core::sse::SseParser;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use super::dsml::{self as dsml, Scrubber};
use super::enforce::Enforcement;
use super::stream::{Accumulator, delta_from};
use super::tools::{self as tools, ToolRequest, ToolSpec};
use crate::sse_error::{StreamErrorFormat, build_stream_error};

/// How long the upstream is given, after it has said FINISHED, to send the last of its answer.
/// DeepSeek sometimes holds the completion body open past FINISHED (most often while the
/// search_results event is still coming) and a reader that waits for that close hangs the client
/// on a stream that has already said everything.
pub const FINISHED_DRAIN: Duration = Duration::from_millis(750);

pub type UpstreamChunks = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

pub const CUT_OFF: &str =
    "deepseek-web: stream ended before completion — the upstream session was cut off";

/// A failure the router acts on: the status, the message, and the wait the upstream announced.
#[derive(Debug, Clone)]
pub struct Failure {
    pub status: u16,
    pub message: String,
    pub retry_after: Option<String>,
    /// The error document, when the failure is an enforcement.
    pub body: Option<Value>,
}

impl Failure {
    pub fn plain(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
            body: None,
        }
    }

    pub fn enforced(enforcement: &Enforcement) -> Self {
        Self {
            status: enforcement.status(),
            message: enforcement.message.clone(),
            retry_after: enforcement.retry_after_header(),
            body: Some(enforcement.error_body()),
        }
    }

    pub fn body_value(&self) -> Value {
        self.body.clone().unwrap_or_else(|| {
            json!({"error": {"message": self.message, "type": "upstream_error", "code": self.status}})
        })
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn response_id() -> String {
    format!(
        "chatcmpl-deepseek-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

/// Folds the upstream body into the caller's accumulator. The accumulator belongs to the caller
/// because what the stream said about the answer has to outlive the read: it decides whether the
/// conversation can be continued and whether the account has to be cooled down.
pub async fn drain<S>(mut upstream: S, accumulator: &mut Accumulator) -> Result<(), String>
where
    S: Stream<Item = Result<Bytes, String>> + Unpin,
{
    let mut parser = SseParser::new();
    while let Some(chunk) = upstream.next().await {
        for event in parser.push(&chunk?) {
            if !event.data.is_empty() {
                accumulator.consume(event.data.as_bytes());
            }
        }
    }
    for event in parser.finish() {
        if !event.data.is_empty() {
            accumulator.consume(event.data.as_bytes());
        }
    }
    Ok(())
}

fn sse_chunk(chunk: &Value) -> Bytes {
    Bytes::from(format!("data: {chunk}\n\n"))
}

fn chunk_doc(id: &str, created: i64, model: &str, delta: Value, finish: Value) -> Value {
    json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    })
}

/// What a streamed turn tells its consumer when it fails: the failure for the router, and the
/// bytes a client already holding HTTP 200 must be given instead (an error frame and `[DONE]`).
#[derive(Debug)]
pub struct StreamFailure {
    pub failure: Failure,
    pub in_band: Bytes,
}

/// Relays the upstream event stream as OpenAI chunks, shared state in `accumulator`.
///
/// The stream is only complete when the upstream says so: a body that closes without FINISHED was
/// cut off (an expired session, a dropped connection), and reporting the partial text as finished
/// is how a client comes to treat a truncated reply as the model's real conclusion. A refusal
/// carried inside the stream ends the turn: emitting the text that arrived beside it would present
/// a partial answer as the model's conclusion.
///
/// DeepSeek's web models reach for their native DSML syntax even when the request declared no
/// tools; the scrubber drops that markup as it arrives, so the client sees the prose around it.
pub fn stream_to_client(
    mut upstream: UpstreamChunks,
    model: String,
    accumulator: Arc<parking_lot::Mutex<Accumulator>>,
) -> impl Stream<Item = Result<Bytes, StreamFailure>> {
    async_stream::stream! {
        let (id, created) = (response_id(), chrono::Utc::now().timestamp());
        let mut parser = SseParser::new();
        let mut scrubber = Scrubber::default();
        let (mut thinking_sent, mut content_sent, mut role_announced) = (0_usize, 0_usize, false);
        let mut scan_error: Option<String> = None;
        'scan: loop {
            let finished = accumulator.lock().saw_finished;
            let next = if finished {
                match tokio::time::timeout(FINISHED_DRAIN, upstream.next()).await {
                    Ok(next) => next,
                    // 750ms past FINISHED the body is closed and the turn answered.
                    Err(_) => break 'scan,
                }
            } else {
                upstream.next().await
            };
            let Some(chunk) = next else { break };
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    scan_error = Some(error);
                    break;
                }
            };
            for event in parser.push(&chunk) {
                if event.data.is_empty() {
                    continue;
                }
                let deltas = {
                    let mut acc = accumulator.lock();
                    acc.consume(event.data.as_bytes());
                    if acc.enforcement.is_some() {
                        continue;
                    }
                    let mut deltas: Vec<Value> = Vec::new();
                    let (thinking, sent) = delta_from(acc.thinking_text(), thinking_sent);
                    if !thinking.is_empty() {
                        let mut delta = json!({"reasoning_content": thinking});
                        thinking_sent = sent;
                        if !role_announced {
                            role_announced = true;
                            delta["role"] = json!("assistant");
                        }
                        deltas.push(delta);
                    }
                    let content = acc.content_text();
                    let tail = content.get(content_sent..).unwrap_or("");
                    let (clean, consumed) = scrubber.scrub(tail);
                    content_sent += consumed;
                    if !clean.is_empty() {
                        let mut delta = json!({"content": clean});
                        if !role_announced {
                            role_announced = true;
                            delta["role"] = json!("assistant");
                        }
                        deltas.push(delta);
                    }
                    deltas
                };
                for delta in deltas {
                    yield Ok(sse_chunk(&chunk_doc(&id, created, &model, delta, Value::Null)));
                }
            }
        }
        if scan_error.is_none() {
            for event in parser.finish() {
                if !event.data.is_empty() {
                    accumulator.lock().consume(event.data.as_bytes());
                }
            }
        }
        if let Some(error) = scan_error {
            yield Err(abort(&error, role_announced));
            return;
        }
        let (enforcement, finished) = {
            let acc = accumulator.lock();
            (acc.enforcement.clone(), acc.saw_finished)
        };
        if let Some(enforcement) = enforcement {
            yield Err(StreamFailure {
                in_band: build_stream_error(enforcement.status(), &enforcement.message, StreamErrorFormat::OpenAi),
                failure: Failure::enforced(&enforcement),
            });
            return;
        }
        if !finished {
            yield Err(abort("stream ended before completion — the upstream session was cut off", role_announced));
            return;
        }
        yield Ok(sse_chunk(&chunk_doc(&id, created, &model, json!({}), json!("stop"))));
        yield Ok(Bytes::from_static(b"data: [DONE]\n\n"));
    }
}

/// An aborted upstream stream reported in-band: HTTP 200 is already on the wire by now, so the
/// failure travels as a chunk carrying an error.
pub fn abort(cause: &str, _opened: bool) -> StreamFailure {
    let message = if cause.contains("cut off") {
        CUT_OFF.to_owned()
    } else {
        format!("deepseek-web: {cause}")
    };
    StreamFailure {
        in_band: build_stream_error(502, "upstream connection lost", StreamErrorFormat::OpenAi),
        failure: Failure::plain(502, message),
    }
}

/// Drives the same stream to completion and returns one `chat.completion` document.
pub async fn collect_to_client(
    upstream: UpstreamChunks,
    model: &str,
    accumulator: &mut Accumulator,
) -> Result<Value, Failure> {
    drain(upstream, accumulator)
        .await
        .map_err(|error| Failure::plain(502, format!("deepseek-web: {error}")))?;
    if let Some(enforcement) = &accumulator.enforcement {
        return Err(Failure::enforced(enforcement));
    }
    if !accumulator.saw_finished {
        return Err(Failure::plain(502, CUT_OFF));
    }
    let mut text = accumulator.content_text();
    if dsml::has_dsml(&text) {
        text = dsml::strip_dsml(&text);
    }
    let mut message = json!({"role": "assistant", "content": text});
    let thinking = accumulator.thinking_text();
    if !thinking.is_empty() {
        message["reasoning_content"] = json!(thinking);
    }
    Ok(completion_doc(model, message, "stop"))
}

fn completion_doc(model: &str, message: Value, finish: &str) -> Value {
    json!({
        "id": response_id(),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
    })
}

// ---- tool turn -------------------------------------------------------------------------

pub struct ToolEnvelope<'a> {
    pub model: &'a str,
    pub tools: &'a [ToolSpec],
    pub stream: bool,
}

/// What the tool turn answers with: one document, or the chunks of a stream.
pub enum Rendered {
    Json(Value),
    Sse(Vec<Value>),
}

impl Rendered {
    #[cfg_attr(not(test), expect(dead_code, reason = "Go tool renderer exposes stream-vs-JSON result selection"))]
    pub fn is_sse(&self) -> bool {
        matches!(self, Self::Sse(_))
    }

    /// The wire bytes: a JSON document, or `data:` frames terminated with `[DONE]`.
    #[cfg_attr(not(test), expect(dead_code, reason = "Go tool renderer serializes JSON and SSE renderings"))]
    pub fn to_bytes(&self) -> Bytes {
        match self {
            Self::Json(doc) => Bytes::from(doc.to_string()),
            Self::Sse(chunks) => {
                let mut out = Vec::new();
                for chunk in chunks {
                    out.extend_from_slice(&sse_chunk(chunk));
                }
                out.extend_from_slice(b"data: [DONE]\n\n");
                Bytes::from(out)
            }
        }
    }
}

/// Re-runs the completion on a fresh upstream session and drains its answer into a fresh
/// accumulator. A malformed tool envelope is not an answer the client can act on: the session it
/// arrived on is abandoned and the repair prompt is completed on a new one. Owning the drain
/// inside the closure keeps the body's lifetime local.
pub type Reissue<'a> = Box<
    dyn FnOnce(String) -> Pin<Box<dyn Future<Output = Result<Accumulator, String>> + Send + 'a>>
        + Send
        + 'a,
>;

/// Reads the turn and writes either a tool call or the model's plain answer. The accumulator is
/// the caller's: when a repair ran, the returned accumulator is the repaired turn's and the
/// caller must adopt it.
pub async fn tool_turn<'a, S>(
    upstream: S,
    envelope: ToolEnvelope<'_>,
    mut accumulator: Accumulator,
    nonce: &str,
    reissue: Option<Reissue<'a>>,
) -> (Accumulator, Result<Rendered, Failure>)
where
    S: Stream<Item = Result<Bytes, String>> + Unpin,
{
    if let Err(error) = drain(upstream, &mut accumulator).await {
        return (
            accumulator,
            Err(Failure::plain(502, format!("deepseek-web: {error}"))),
        );
    }
    // A refusal the upstream streamed instead of answering reaches the client as the status it
    // is. Nothing has been written yet on this path, so the failure travels as a status.
    if let Some(enforcement) = &accumulator.enforcement {
        let failure = Failure::enforced(enforcement);
        return (accumulator, Err(failure));
    }
    if !accumulator.saw_finished {
        return (accumulator, Err(Failure::plain(502, CUT_OFF)));
    }
    let mut text = accumulator.content_text();
    let mut calls = tools::extract_tool_calls(&text, envelope.tools, nonce);
    if calls.is_empty()
        && !nonce.is_empty()
        && let Some(reissue) = reissue
        && tools::has_malformed_tool_intent(&text, envelope.tools)
    {
        // The model expressed a call the parser could not bind. One retry on a fresh session with
        // the contract restated, because a second only adds another request to an account the
        // site is already challenging.
        match reissue(tools::repair_prompt(&text)).await {
            Err(error) => {
                return (
                    accumulator,
                    Err(Failure::plain(502, format!("deepseek-web: {error}"))),
                );
            }
            Ok(repaired) => accumulator = repaired,
        }
        if let Some(enforcement) = &accumulator.enforcement {
            let failure = Failure::enforced(enforcement);
            return (accumulator, Err(failure));
        }
        if !accumulator.saw_finished {
            return (accumulator, Err(Failure::plain(502, CUT_OFF)));
        }
        text = accumulator.content_text();
        calls = tools::extract_tool_calls(&text, envelope.tools, nonce);
        if calls.is_empty() && tools::has_malformed_tool_markup(&text) {
            return (
                accumulator,
                Err(Failure::plain(
                    502,
                    "deepseek-web: the model emitted an invalid tool call after repair",
                )),
            );
        }
    }
    if !calls.is_empty() {
        // Anything the model wrote around the calls is real content and belongs to the client:
        // dropping it produces a message with null content, which an agent reads as an empty
        // stop and retries. Taken once for the whole turn, not per call.
        let raws: Vec<&str> = calls.iter().map(|call| call.raw.as_str()).collect();
        let preamble = tools::surrounding_text(&text, &raws);
        let rendered = if envelope.stream {
            Rendered::Sse(streamed_tool_call_chunks(envelope.model, &calls, &preamble))
        } else {
            let message = tools::tool_call_message(&calls, &preamble);
            let finish = tools::finish_reason(&message);
            Rendered::Json(completion_doc(envelope.model, message, finish))
        };
        return (accumulator, Ok(rendered));
    }
    // A DSML block naming a tool the client never declared is markup, not an answer.
    if dsml::has_dsml(&text) {
        let stripped = dsml::strip_dsml(&text);
        if !stripped.is_empty() {
            text = stripped;
        }
    }
    let mut message = json!({"role": "assistant", "content": text});
    let thinking = accumulator.thinking_text().to_owned();
    if !thinking.is_empty() {
        message["reasoning_content"] = json!(thinking);
    }
    let rendered = if envelope.stream {
        Rendered::Sse(streamed_message_chunks(envelope.model, &message, &thinking))
    } else {
        let finish = tools::finish_reason(&message);
        Rendered::Json(completion_doc(envelope.model, message, finish))
    };
    (accumulator, Ok(rendered))
}

/// Every recovered call as SSE, each in its own frame with its `index`. That field is what tells
/// a client two calls are two calls: sent in one frame with no index, the client concatenated the
/// two argument objects into `{}{}`, a tool call whose arguments are not JSON. The arguments go
/// out whole, because buffering them was the point.
pub fn streamed_tool_call_chunks(model: &str, calls: &[ToolRequest], preamble: &str) -> Vec<Value> {
    let (id, created) = (response_id(), chrono::Utc::now().timestamp());
    let mut chunks = Vec::with_capacity(calls.len() + 1);
    for (index, call) in calls.iter().enumerate() {
        let mut delta = json!({
            "role": "assistant",
            "tool_calls": [{
                "index": index,
                "id": tools::tool_call_id(&call.name),
                "type": "function",
                "function": {"name": call.name, "arguments": call.arguments},
            }],
        });
        // The model's prose belongs to the first frame: only the assistant turn starts with it.
        if index == 0 && !preamble.is_empty() {
            delta["content"] = json!(preamble);
        }
        chunks.push(chunk_doc(&id, created, model, delta, Value::Null));
    }
    let message = tools::tool_call_message(calls, preamble);
    chunks.push(chunk_doc(
        &id,
        created,
        model,
        json!({}),
        json!(tools::finish_reason(&message)),
    ));
    chunks
}

/// One buffered message in the SSE shape a streaming client expects. A client that sent
/// `stream:true` and got a single document waited forever for a terminator.
fn streamed_message_chunks(model: &str, message: &Value, thinking: &str) -> Vec<Value> {
    let (id, created) = (response_id(), chrono::Utc::now().timestamp());
    let mut delta = json!({});
    if !thinking.is_empty() {
        delta["reasoning_content"] = json!(thinking);
    }
    if let Some(calls) = message.get("tool_calls") {
        delta["tool_calls"] = calls.clone();
    }
    if let Some(content) = message
        .get("content")
        .and_then(Value::as_str)
        .filter(|content| !content.is_empty())
    {
        delta["content"] = json!(content);
    }
    delta["role"] = json!("assistant");
    vec![
        chunk_doc(&id, created, model, delta, Value::Null),
        chunk_doc(
            &id,
            created,
            model,
            json!({}),
            json!(tools::finish_reason(message)),
        ),
    ]
}
