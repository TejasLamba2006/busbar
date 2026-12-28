//! Gemini Web (gemini.google.com) executor.
//!
//! The direct path: `GET /app` hands a plain client the session tokens and the same
//! `StreamGenerate` endpoint the page's own JavaScript posts to answers a turn, anonymously or
//! with a pasted `__Secure-1PSID` cookie. The anonymous session is served Flash-Lite only and a
//! request for anything else is answered by Flash-Lite under the requested name, which is why a
//! turn resolves the model against the live registry first and verifies the identity that comes
//! back instead of trusting the request.

use async_trait::async_trait;
use bytes::Bytes;
use busbar_core::{Error, Result, Usage};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::web_output::{ChunkSink, completion_body};
use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor};

#[path = "gemini_web_frames.rs"]
pub mod frames;
#[path = "gemini_web_image.rs"]
pub mod image;
#[path = "gemini_web_payload.rs"]
pub mod payload;
#[path = "gemini_web_rotation.rs"]
pub mod rotation;
#[path = "gemini_web_session.rs"]
pub mod session;

#[cfg(test)]
#[path = "gemini_web_test.rs"]
mod gemini_web_test;

use frames::Line;
use image::failure;
use payload::{Envelope, Model, ToolChoice};
use session::{LineReader, TurnError};

use payload::has_session_timestamp;

static CALL_SEQ: AtomicU64 = AtomicU64::new(0);

fn call_id(name: &str) -> String {
    format!(
        "call_{name}_{}",
        CALL_SEQ.fetch_add(1, Ordering::Relaxed) + 1
    )
}

fn completion_id() -> String {
    format!(
        "chatcmpl-gemini-web-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

/// Explains an unavailable model in terms of the credential the session presented: telling a
/// caller with an expired cookie that an anonymous session reaches one model sends them looking
/// for the cookie they already pasted.
pub fn only_model_advice(cookie: &str) -> &'static str {
    if cookie.is_empty() {
        "An anonymous session reaches one model — configure the cookie header of a signed-in gemini.google.com tab to reach the others."
    } else if !has_session_timestamp(cookie) {
        "The configured cookie carries no __Secure-1PSIDTS, so gemini.google.com answers it as an anonymous visitor and the session reaches one model. Copy the whole cookie header, including __Secure-1PSIDTS."
    } else {
        "The configured session reaches this one model only — a signed-in tab that can use the others needs the cookie pasted again."
    }
}

/// Maps an error raised before a turn started onto the status the router acts on: a credential
/// the site refuses is a 401 (cool the connection down), a site fault a 502.
pub fn classify_failure(error: &TurnError) -> Error {
    match error {
        TurnError::SessionRefused => failure(401, error.to_string()),
        TurnError::Rpc(rpc) => failure(rpc.status, format!("gemini-web: {}", rpc.message)),
        TurnError::Status { status, .. } => match status {
            401 | 403 => failure(401, format!("gemini-web: {error}")),
            429 => failure(429, format!("gemini-web: {error}")),
            _ => failure(502, format!("gemini-web: {error}")),
        },
        TurnError::Other(_) => failure(502, format!("gemini-web: {error}")),
    }
}

/// Renders the tool declarations plus the tool_choice rules the shared renderer does not know.
pub fn render_tools(tools: &[Value], choice: &Value) -> String {
    let mode = payload::tool_choice(choice);
    if mode == ToolChoice::None {
        return String::new();
    }
    let specs = super::deepseek_web::tools::parse_tools(Some(&Value::Array(tools.to_vec())))
        .unwrap_or_default();
    let mut out = super::deepseek_web::tools::render_tools(&specs, "");
    match mode {
        ToolChoice::Required => out.push_str(
            "\n\nYou MUST call one of the tools above in this reply. Answering in prose is a failure — the caller is waiting for a tool call.\n",
        ),
        ToolChoice::Named => out.push_str(&format!(
            "\n\nYou MUST call the tool {:?} in this reply. Answering in prose is a failure — the caller is waiting for that call.\n",
            payload::tool_choice_name(choice)
        )),
        _ => {}
    }
    out
}

/// Accumulates one answer and derives the streaming deltas from the whole-answer frames.
struct Turn {
    requested: String,
    resolved: Model,
    cookie: String,
    tools: Vec<Value>,
    tools_enabled: bool,
    prompt: String,
    text: String,
    thinking: String,
    served: String,
    label: String,
    started: bool,
    done: bool,
    emit: Option<Emitter>,
}

/// The delta arithmetic of a streamed answer: the site sends the answer *so far*, the client
/// expects what is new, and an answer already sent is never revised.
struct Emitter {
    id: String,
    created: i64,
    model: String,
    sent_text: usize,
    sent_think: usize,
    role_sent: bool,
}

impl Emitter {
    fn new(model: &str) -> Self {
        Self {
            id: completion_id(),
            created: chrono::Utc::now().timestamp(),
            model: model.to_owned(),
            sent_text: 0,
            sent_think: 0,
            role_sent: false,
        }
    }

    fn chunk(&mut self, mut delta: Value, finish: Value, usage: Option<Value>) -> Value {
        if !self.role_sent {
            self.role_sent = true;
            delta["role"] = json!("assistant");
        }
        let mut chunk = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        });
        if let Some(usage) = usage {
            chunk["usage"] = usage;
        }
        chunk
    }

    fn delta(sent: usize, current: &str) -> Result<Option<(String, usize)>> {
        if current.len() < sent {
            return Err(failure(
                502,
                "gemini-web: gemini.google.com revised an answer it had already streamed",
            ));
        }
        if current.len() == sent {
            return Ok(None);
        }
        Ok(current
            .get(sent..)
            .map(|delta| (delta.to_owned(), current.len())))
    }
}

impl Turn {
    fn verify_identity(&self) -> Result<()> {
        if self.served.is_empty() || self.served == self.resolved.id {
            return Ok(());
        }
        let advice = if self.cookie.is_empty() {
            "An anonymous session reaches one model only."
        } else {
            "The configured __Secure-1PSID cannot reach the requested model — the session it produced was served a different one."
        };
        let named = if self.label.is_empty() {
            &self.served
        } else {
            &self.label
        };
        Err(failure(
            502,
            format!(
                "gemini-web was asked for {:?} and the session answered with {named:?} — the account cannot reach the requested model. {advice}",
                self.requested
            ),
        ))
    }

    /// Folds one parsed line in, returning the chunks it produced when streaming.
    fn apply(&mut self, line: &Line) -> Result<Vec<Value>> {
        let mut chunks = Vec::new();
        if !line.cid.is_empty() || line.started {
            self.started = true;
        }
        if !line.served_model_id.is_empty() && line.served_model_id != self.served {
            self.served = line.served_model_id.clone();
            self.label = line.served_model_label.clone();
            // The identity arrives before any answer text, so a substitution is refused
            // before the client has seen anything.
            self.verify_identity()?;
        }
        for frame in &line.frames {
            self.started = true;
            self.done |= frame.done;
            if !frame.thoughts.is_empty() {
                self.thinking = frame.thoughts.clone();
            }
            if !frame.text.is_empty() {
                self.text = frame.text.clone();
            }
            let Some(emit) = self.emit.as_mut() else {
                continue;
            };
            if let Some((delta, sent)) = Emitter::delta(emit.sent_think, &self.thinking)? {
                emit.sent_think = sent;
                chunks.push(emit.chunk(json!({"reasoning_content": delta}), Value::Null, None));
            }
            if let Some((delta, sent)) = Emitter::delta(emit.sent_text, &self.text)? {
                emit.sent_text = sent;
                chunks.push(emit.chunk(json!({"content": delta}), Value::Null, None));
            }
        }
        Ok(chunks)
    }

    fn answered(&self) -> bool {
        self.started
            && (!self.text.trim().is_empty() || !self.thinking.trim().is_empty() || self.done)
    }

    fn usage(&self) -> Value {
        payload::build_usage(&self.prompt, &self.text, &self.thinking)
    }

    /// The calls a tool-calling turn asked for. A call whose arguments violate the declared
    /// schema is dropped: the client would fail on it and the model's prose is the better answer.
    fn tool_calls(&self) -> Vec<super::deepseek_web::tools::ToolRequest> {
        if !self.tools_enabled || self.tools.is_empty() || self.text.trim().is_empty() {
            return Vec::new();
        }
        let specs =
            super::deepseek_web::tools::parse_tools(Some(&Value::Array(self.tools.clone())))
                .unwrap_or_default();
        super::deepseek_web::tools::extract_tool_calls(&self.text, &specs, "")
            .into_iter()
            .filter(|call| payload::valid_tool_arguments(&self.tools, &call.name, &call.arguments))
            .collect()
    }

    fn preamble(&self, calls: &[super::deepseek_web::tools::ToolRequest]) -> String {
        if calls.is_empty() {
            return String::new();
        }
        let raws: Vec<&str> = calls.iter().map(|call| call.raw.as_str()).collect();
        super::deepseek_web::tools::surrounding_text(&self.text, &raws)
    }
}

fn report_usage(metrics: &ExecMetrics, usage: &Value) {
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    metrics.set_usage(Usage {
        prompt_tokens: count("prompt_tokens"),
        completion_tokens: count("completion_tokens"),
        reasoning_tokens: usage
            .pointer("/completion_tokens_details/reasoning_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        ..Usage::default()
    });
}

fn sse_headers() -> http::HeaderMap {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    headers
}

pub struct GeminiWebExecutor;

#[async_trait]
impl Executor for GeminiWebExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let envelope = Envelope::parse(&req.body);
        if envelope.messages.is_empty() {
            return Err(failure(400, "gemini-web received an empty messages array"));
        }
        let Some(mut prompt) = payload::messages_to_prompt(&envelope.messages) else {
            return Err(failure(
                400,
                "gemini-web received a request with no text content",
            ));
        };
        // A client that declared tools with tool_choice "none" wants no tools called, so the
        // declarations are not rendered and no call is recovered from the answer.
        let tools_enabled = !envelope.tools.is_empty()
            && payload::tool_choice(&envelope.tool_choice) != ToolChoice::None;
        if tools_enabled {
            prompt = format!(
                "{}\n\n{prompt}",
                render_tools(&envelope.tools, &envelope.tool_choice)
            );
        }

        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url)
            .to_owned();
        let client = crate::pool::shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &base, &req.conn_data)
            .await?;
        let credential = payload::cookie_header(&req.credential);
        let session =
            session::session_for(&credential, session::Endpoints::for_base(&base), client);

        let requested = match req.model.trim() {
            "" => envelope.requested_model(),
            model => model.rsplit('/').next().unwrap_or(model).to_owned(),
        };
        let models = session
            .available_models()
            .await
            .map_err(|error| classify_failure(&error))?;
        let Some(model) = payload::resolve_model(&models, &requested).cloned() else {
            return Err(failure(
                400,
                format!(
                    "gemini-web cannot be served {requested:?} by this session; it offers {}. {}",
                    payload::available_models(&models),
                    only_model_advice(&session.cookie)
                ),
            ));
        };
        let attachments =
            image::upload_attachments(&session, &envelope.messages, req.proxy_url.as_deref())
                .await?;
        let level = payload::clamp_thinking_level(
            Some(&model),
            payload::thinking_level(&envelope, Some(&model)),
        );
        let response = session
            .open_turn(&prompt, level, &model, &attachments)
            .await
            .map_err(|error| classify_failure(&error))?;

        let streamed = req.stream && !(tools_enabled && !envelope.tools.is_empty());
        let turn = Turn {
            requested: requested.clone(),
            resolved: model,
            cookie: session.cookie.clone(),
            tools: envelope.tools.clone(),
            tools_enabled,
            prompt,
            text: String::new(),
            thinking: String::new(),
            served: String::new(),
            label: String::new(),
            started: false,
            done: false,
            emit: streamed.then(|| Emitter::new(&requested)),
        };
        let metrics = Arc::new(ExecMetrics::default());
        let reader = LineReader::new(response);
        if streamed {
            stream_turn(turn, reader, req, metrics).await
        } else {
            buffered_turn(turn, reader, req, metrics).await
        }
    }
}

/// Reads the next parsed line, mapping parse failures and in-band RPC errors to `TurnError`.
async fn next_line(reader: &mut LineReader) -> std::result::Result<Option<Line>, TurnError> {
    loop {
        let Some(raw) = reader.next().await? else {
            return Ok(None);
        };
        match frames::parse_line(&raw) {
            Ok(None) => continue,
            Ok(Some(line)) => {
                if let Some(error) = line.rpc_error.clone() {
                    return Err(TurnError::Rpc(error));
                }
                return Ok(Some(line));
            }
            Err(message) => return Err(TurnError::Other(message)),
        }
    }
}

fn mid_turn_failure(error: TurnError) -> Error {
    match &error {
        TurnError::Rpc(rpc) if rpc.kind == "model_invalid" => {
            failure(400, format!("gemini-web: {}", rpc.message))
        }
        _ => classify_failure(&error),
    }
}

async fn buffered_turn(
    mut turn: Turn,
    mut reader: LineReader,
    req: ExecRequest,
    metrics: Arc<ExecMetrics>,
) -> Result<ExecResponse> {
    loop {
        match next_line(&mut reader).await {
            Ok(Some(line)) => {
                turn.apply(&line)?;
            }
            Ok(None) => break,
            Err(error) => return Err(mid_turn_failure(error)),
        }
    }
    if !turn.answered() {
        return Err(failure(
            502,
            "gemini-web: gemini.google.com ended the stream without an answer",
        ));
    }
    turn.verify_identity()?;
    let usage = turn.usage();
    report_usage(&metrics, &usage);
    metrics.mark_ttft(req.started);

    let calls = turn.tool_calls();
    let (message, finish) = if calls.is_empty() {
        let mut message = json!({"role": "assistant", "content": turn.text});
        let thinking = turn.thinking.trim();
        if !thinking.is_empty() {
            message["reasoning_content"] = json!(thinking);
        }
        (message, "stop")
    } else {
        let preamble = turn.preamble(&calls);
        let tool_calls: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                json!({
                    "index": index, "id": call_id(&call.name), "type": "function",
                    "function": {"name": call.name, "arguments": call.arguments},
                })
            })
            .collect();
        (
            json!({
                "role": "assistant",
                "content": if preamble.is_empty() { Value::Null } else { json!(preamble) },
                "tool_calls": tool_calls,
            }),
            "tool_calls",
        )
    };

    if req.stream {
        // Tool calls only exist once the answer is whole, so a streaming client gets them as
        // frames written at the end: one per call, with its index and whole arguments.
        let mut emitter = Emitter::new(&turn.requested);
        let mut sink = ChunkSink::new(req.client_format);
        let mut out = Vec::new();
        let mut write = |chunk: Value, sink: &mut ChunkSink| out.extend(sink.feed(&chunk));
        if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
            for (index, call) in tool_calls.iter().enumerate() {
                let mut delta = json!({"tool_calls": [call]});
                if index == 0
                    && let Some(content) = message.get("content").filter(|c| !c.is_null())
                {
                    delta["content"] = content.clone();
                }
                write(emitter.chunk(delta, Value::Null, None), &mut sink);
            }
        } else {
            if let Some(thinking) = message.get("reasoning_content") {
                write(
                    emitter.chunk(json!({"reasoning_content": thinking}), Value::Null, None),
                    &mut sink,
                );
            }
            write(
                emitter.chunk(json!({"content": turn.text}), Value::Null, None),
                &mut sink,
            );
        }
        write(
            emitter.chunk(json!({}), json!(finish), Some(usage)),
            &mut sink,
        );
        out.extend(sink.finish());
        let body: Vec<u8> = out.iter().flat_map(|chunk| chunk.iter().copied()).collect();
        return Ok(ExecResponse {
            status: 200,
            headers: sse_headers(),
            body: ExecBody::Buffered(Bytes::from(body)),
            metrics,
        });
    }

    let completion = json!({
        "id": completion_id(),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": turn.requested,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": usage,
    });
    Ok(ExecResponse {
        status: 200,
        headers: http::HeaderMap::new(),
        body: ExecBody::Buffered(completion_body(req.client_format, &completion)?),
        metrics,
    })
}

/// A plain streaming turn: deltas leave as frames arrive. Nothing is committed until the first
/// chunk exists, so a turn that fails before it (unknown model identity, refused session) still
/// carries the status the router needs instead of a 200 that says nothing.
async fn stream_turn(
    mut turn: Turn,
    mut reader: LineReader,
    req: ExecRequest,
    metrics: Arc<ExecMetrics>,
) -> Result<ExecResponse> {
    let format = req.client_format;
    let started = req.started;
    let stream_metrics = metrics.clone();
    let mut stream: crate::ByteStream = Box::pin(async_stream::stream! {
        let mut sink = ChunkSink::new(format);
        let mut opened = false;
        loop {
            match next_line(&mut reader).await {
                Ok(Some(line)) => match turn.apply(&line) {
                    Ok(chunks) => {
                        for chunk in chunks {
                            if !opened {
                                opened = true;
                                stream_metrics.mark_ttft(started);
                            }
                            for frame in sink.feed(&chunk) {
                                yield Ok(frame);
                            }
                        }
                    }
                    Err(error) => {
                        if opened {
                            yield Ok(sink.error(502, &error.to_string()));
                        } else {
                            yield Err(error);
                        }
                        return;
                    }
                },
                Ok(None) => break,
                Err(error) => {
                    let error = mid_turn_failure(error);
                    if opened {
                        // HTTP 200 is already on the wire, so the failure travels in-band.
                        let (status, message) = match &error {
                            Error::Upstream { status, body } => (*status, body.clone()),
                            other => (502, other.to_string()),
                        };
                        yield Ok(sink.error(status, &message));
                    } else {
                        yield Err(error);
                    }
                    return;
                }
            }
        }
        if !turn.answered() {
            let error = failure(502, "gemini-web: gemini.google.com ended the stream without an answer");
            if opened { yield Ok(sink.error(502, &error.to_string())); } else { yield Err(error); }
            return;
        }
        if let Err(error) = turn.verify_identity() {
            if opened { yield Ok(sink.error(502, &error.to_string())); } else { yield Err(error); }
            return;
        }
        let usage = turn.usage();
        report_usage(&stream_metrics, &usage);
        if let Some(emit) = turn.emit.as_mut() {
            // An answer that was never emitted still has to be a well-formed stream.
            if !opened {
                for frame in sink.feed(&emit.chunk(json!({"content": ""}), Value::Null, None)) {
                    yield Ok(frame);
                }
            }
            for frame in sink.feed(&emit.chunk(json!({}), json!("stop"), Some(usage))) {
                yield Ok(frame);
            }
        }
        for frame in sink.finish() {
            yield Ok(frame);
        }
    });
    // Peek: the first item decides between a status and a stream.
    use futures::StreamExt;
    match stream.next().await {
        Some(Ok(first)) => {
            let rest = futures::stream::once(async move { Ok(first) }).chain(stream);
            Ok(ExecResponse {
                status: 200,
                headers: sse_headers(),
                body: ExecBody::Stream(Box::pin(rest)),
                metrics,
            })
        }
        Some(Err(error)) => Err(error),
        None => Err(failure(
            502,
            "gemini-web: gemini.google.com ended the stream without an answer",
        )),
    }
}
