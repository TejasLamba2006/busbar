//! Routes a chat completion through chat.deepseek.com's web API using a browser-login credential.
//!
//! The turn is four upstream calls: exchange the pasted userToken for a short-lived access token,
//! open a chat session, fetch and answer a proof of work, then stream the completion. Each can
//! fail independently, and each failure has to surface as the status the router can act on (a 401
//! so the account is rotated, a 429 so the client backs off) rather than one opaque 502.
//!
//! Stealth mode (see `stealth`) decides how closely the turn imitates the site's own
//! client: the browser fingerprint, whether the conversation is pinned to one upstream session
//! with only its new tail sent, and how many turns one account may run at once.

#[path = "deepseek_web_client.rs"]
pub mod client;
#[path = "deepseek_web_delivery.rs"]
pub mod delivery;
#[path = "deepseek_web_dsml.rs"]
pub mod dsml;
#[path = "deepseek_web_enforce.rs"]
pub mod enforce;
#[path = "deepseek_web_pow.rs"]
pub mod pow;
#[path = "deepseek_web_prompt.rs"]
pub mod prompt;
#[path = "deepseek_web_session.rs"]
pub mod session;
#[path = "deepseek_web_stealth.rs"]
pub mod stealth;
#[path = "deepseek_web_stream.rs"]
pub mod stream;
#[path = "deepseek_web_tools.rs"]
pub mod tools;

#[cfg(test)]
#[path = "deepseek_web_browser_go_test.rs"]
mod deepseek_web_browser_go_test;
#[cfg(test)]
#[path = "deepseek_web_dsml_go_test.rs"]
mod deepseek_web_dsml_go_test;
#[cfg(test)]
#[path = "deepseek_web_loop_go_test.rs"]
mod deepseek_web_loop_go_test;
#[cfg(test)]
#[path = "deepseek_web_misc_go_test.rs"]
mod deepseek_web_misc_go_test;
#[cfg(test)]
#[path = "deepseek_web_parity_go_test.rs"]
mod deepseek_web_parity_go_test;
#[cfg(test)]
#[path = "deepseek_web_stealth_go_test.rs"]
mod deepseek_web_stealth_go_test;
#[cfg(test)]
#[path = "deepseek_web_test.rs"]
mod deepseek_web_test;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use busbar_core::{Error, Result};
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use super::web_output::{ChunkSink, completion_body};
use crate::sse_error::{StreamErrorFormat, build_stream_error};
use crate::{ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor};
use client::{CompletionRequest, Turn, auth_failure, close_session, queue_close};
use delivery::{Failure, Reissue, StreamFailure, ToolEnvelope, UpstreamChunks};
use prompt::Envelope;
use session::{SESSIONS, SessionClaim};
use stealth::{GATES, Release, Stealth};
use stream::Accumulator;

pub struct DeepseekWebExecutor;

/// The session one turn runs against, and the claim that produced it.
struct SessionState {
    id: String,
    /// What the turn must send: the prompt tail, the parent to thread on, and whether the store
    /// may be written when the turn ends.
    claim: SessionClaim,
    /// The conversation's store key; empty when this turn cannot pin.
    key: String,
    /// True when this turn opened the upstream session, which decides whether abandoning it
    /// closes it upstream.
    created_here: bool,
}

/// Everything a turn must undo or settle however it ends. Dropping it unfinished (a client that
/// went away mid-stream) still forgets the session, queues its retirement and frees the account's
/// slot, so no path leaks a busy session or narrows the account.
struct TurnGuard {
    turn: Turn,
    user_token: String,
    access_token: String,
    session: SessionState,
    prompt: String,
    release: Release,
    done: bool,
}

/// What the stream said about the answer, which is all settlement needs.
struct Outcome {
    finished: bool,
    enforced: bool,
    message_id: Option<i64>,
}

impl From<&Accumulator> for Outcome {
    fn from(acc: &Accumulator) -> Self {
        Self {
            finished: acc.saw_finished,
            enforced: acc.enforcement.is_some(),
            message_id: acc.response_message_id,
        }
    }
}

impl TurnGuard {
    /// Keeps the conversation's session when the turn produced something the next turn can
    /// continue from, and drops it otherwise. A session is only worth pinning when the turn
    /// finished, the upstream named the answer it produced, and nothing said the account was
    /// refused.
    fn settle(&self, acc: &Outcome, failed: bool) -> bool {
        let session = &self.session;
        if session.key.is_empty() || !session.claim.pin {
            return false;
        }
        if failed || acc.enforced || !acc.finished {
            SESSIONS.forget(&session.key, &session.id);
            return false;
        }
        SESSIONS.commit(
            &session.claim,
            &session.key,
            &session.id,
            &self.prompt,
            acc.message_id,
        );
        SESSIONS.holds(&session.key, &session.id)
    }

    /// Drops a conversation's session after a turn that must not continue it. A session this turn
    /// created is retired upstream; a reused one is only forgotten, because the next turn must
    /// not assume a refused turn was recorded.
    async fn abandon(&self) {
        let session = &self.session;
        if !session.key.is_empty() && session.claim.pin {
            SESSIONS.forget(&session.key, &session.id);
        }
        if session.created_here {
            close_session(
                &self.turn,
                &self.user_token,
                &self.access_token,
                &session.id,
            )
            .await;
        }
    }

    /// The end of a turn: settle the session, retire it when nothing will thread on it, and free
    /// the account's slot after the randomized quiet window.
    async fn finish(&mut self, acc: &Outcome, failed: bool) {
        self.done = true;
        if !self.settle(acc, failed) {
            close_session(
                &self.turn,
                &self.user_token,
                &self.access_token,
                &self.session.id,
            )
            .await;
        }
        stealth::release_after_turn(self.release.clone(), self.turn.stealth.call_gap);
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let session = &self.session;
        if !session.key.is_empty() && session.claim.pin {
            SESSIONS.forget(&session.key, &session.id);
        }
        if !queue_close(&self.turn, &self.user_token, &session.id)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (turn, token, id) = (
                self.turn.clone(),
                self.access_token.clone(),
                session.id.clone(),
            );
            runtime.spawn(async move { turn.delete_session(&token, &id).await });
        }
        self.release.release();
    }
}

fn failure_error(failure: &Failure) -> Error {
    Error::Upstream {
        status: failure.status,
        body: failure.message.clone(),
    }
}

fn plain(status: u16, message: impl Into<String>) -> Error {
    Error::Upstream {
        status,
        body: message.into(),
    }
}

/// A failure carrying a document or a wait (an enforcement) travels as a status response, so the
/// router reads Retry-After; a plain one as an error.
fn failure_response(
    failure: Failure,
    stream: bool,
    metrics: Arc<ExecMetrics>,
) -> Result<ExecResponse> {
    if failure.body.is_none() && failure.retry_after.is_none() {
        return Err(failure_error(&failure));
    }
    let mut headers = http::HeaderMap::new();
    if let Some(wait) = &failure.retry_after
        && let Ok(value) = http::HeaderValue::from_str(wait)
    {
        headers.insert(http::header::RETRY_AFTER, value);
    }
    let body = if stream {
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("text/event-stream"),
        );
        build_stream_error(failure.status, &failure.message, StreamErrorFormat::OpenAi)
    } else {
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
        Bytes::from(failure.body_value().to_string())
    };
    Ok(ExecResponse {
        status: failure.status,
        headers,
        body: ExecBody::Buffered(body),
        metrics,
    })
}

fn sse_headers() -> http::HeaderMap {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    headers
}

/// Renders the conversation as the single prompt string the web API accepts, tool declarations
/// folded in. A pinned conversation renders as a stable transcript, because only the tail of each
/// prompt is sent: the same conversation has to render the same way from turn to turn.
fn turn_prompt(
    envelope: &Envelope,
    conn: &serde_json::Map<String, Value>,
    stealth: &Stealth,
) -> String {
    let prompt = prompt::messages_to_prompt(
        &envelope.messages,
        prompt::history_window(conn),
        stealth.persist_session,
    );
    let prompt = prompt::clamp_prompt(&prompt, prompt::max_prompt_chars(conn));
    if prompt.is_empty() || envelope.tools.is_empty() {
        return prompt;
    }
    format!("{}\n\n{prompt}", tools::render_tools(&envelope.tools, ""))
}

fn body_chunks(response: reqwest::Response) -> UpstreamChunks {
    Box::pin(
        response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|error| error.to_string())),
    )
}

fn whole_body(body: Bytes) -> UpstreamChunks {
    Box::pin(futures::stream::once(async move { Ok::<_, String>(body) }))
}

/// An enforcement body is not a turn. The account mute and the application errors arrive as HTTP
/// 200 with a JSON payload; a reader that treated one as an empty stream would report the account
/// as merely cut off, which is how a briefly muted account earns a longer mute. The body is put
/// back for the caller.
async fn enforcement_from_response(
    response: reqwest::Response,
) -> (Option<enforce::Enforcement>, UpstreamChunks) {
    let event_stream = response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_lowercase().starts_with("text/event-stream"));
    if event_stream {
        return (None, body_chunks(response));
    }
    let body = response.bytes().await.unwrap_or_default();
    if body.is_empty() {
        return (None, whole_body(body));
    }
    (enforce::from_body(&body), whole_body(body))
}

#[async_trait]
impl Executor for DeepseekWebExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let envelope = Envelope::parse(&req.body).map_err(Error::bad_request)?;
        let user_token = client::user_token(&req.credential);
        if user_token.is_empty() {
            return Err(plain(
                400,
                "deepseek-web needs a userToken — paste the value from chat.deepseek.com DevTools → Application → Local Storage → userToken",
            ));
        }
        if envelope.messages.is_empty() {
            return Err(plain(400, "deepseek-web received an empty messages array"));
        }
        let stealth = stealth::stealth_for(&req.conn_data);
        let prompt = turn_prompt(&envelope, &req.conn_data, &stealth);
        if prompt.is_empty() {
            return Err(plain(
                400,
                "deepseek-web received a request with no text content",
            ));
        }
        let model = if envelope.model.is_empty() {
            req.model.clone()
        } else {
            envelope.model.clone()
        };
        let options = prompt::resolve_model_options(&model, &envelope);

        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .filter(|base| !base.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if req.upstream.url.trim().is_empty() {
                    format!("{}{}", stealth::WEB_BASE, stealth::COMPLETION_PATH)
                } else {
                    req.upstream.url.clone()
                }
            });
        let http_client = crate::pool::shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &base, &req.conn_data)
            .await?;
        let turn = Turn::new(http_client, &base, stealth.clone());
        let metrics = Arc::new(ExecMetrics::default());

        // A turn that leaves in lockstep with its neighbours is not what a person typing
        // produces, and an agent client dispatches several turns at once.
        stealth::pause(stealth.jitter).await;

        // One account, at most max_concurrency turns at a time. A burst is what turns a busy
        // account into a limited one, so the over-cap turns wait here. The slot is freed after a
        // randomized quiet window rather than the moment the answer is written: two generations
        // overlapping on one account is the measured trigger of the account-level restriction.
        let release = GATES
            .acquire(
                &CancellationToken::new(),
                &user_token,
                stealth.max_concurrency,
                stealth::QUEUE_WAIT,
            )
            .await
            .map_err(|error| plain(429, format!("deepseek-web: {error}")))?;

        let access_token = match turn.acquire_access_token(&user_token).await {
            Ok(token) => token,
            Err(error) => {
                release.release();
                let (status, message) = auth_failure(&error, &user_token);
                return Err(plain(status, message));
            }
        };

        // With persistence on, the conversation's pinned session is reused and only the new tail
        // is sent. Every case that cannot reuse falls back to a fresh session carrying the whole
        // prompt, which is the plain behaviour and always correct.
        let mut state = SessionState {
            id: String::new(),
            claim: SessionClaim {
                tail: prompt.clone(),
                ..SessionClaim::default()
            },
            key: String::new(),
            created_here: false,
        };
        if stealth.persist_session {
            state.key = session::session_key(
                &user_token,
                &req.session_id,
                &session::first_message_fingerprint(&envelope.messages),
            );
            state.claim = SESSIONS.claim(&state.key, &prompt);
        }
        state.id = state.claim.session_id.clone();
        if !state.claim.reuse {
            match turn.create_session(&access_token).await {
                Ok(id) => {
                    state.id = id;
                    state.created_here = true;
                }
                Err(error) => {
                    // The claim marked a reused session busy; nothing was reused here, but a
                    // pinned entry must not stay claimed.
                    release.release();
                    let (status, message) = auth_failure(&error, &user_token);
                    return Err(plain(status, message));
                }
            }
        }
        tracing::debug!(
            "deepseek-web: turn (stealth={}, reused={}, persist={}, max_concurrency={})",
            stealth.enabled,
            state.claim.reuse,
            stealth.persist_session,
            stealth.max_concurrency
        );

        let mut guard = TurnGuard {
            turn: turn.clone(),
            user_token: user_token.clone(),
            access_token: access_token.clone(),
            session: state,
            prompt: prompt.clone(),
            release,
            done: false,
        };

        let completion = |session_id: &str, parent: Option<i64>, prompt: &str| CompletionRequest {
            chat_session_id: session_id.to_owned(),
            parent_message_id: parent,
            model_type: options.model_type,
            prompt: prompt.to_owned(),
            thinking_enabled: options.thinking,
            search_enabled: options.search,
        };

        let mut result = turn
            .completion(
                &access_token,
                &completion(
                    &guard.session.id,
                    guard.session.claim.parent_message_id,
                    &guard.session.claim.tail,
                ),
            )
            .await;
        if let Err(error) = &result
            && guard.session.claim.reuse
            && !error.is_auth()
        {
            // The pinned session failed at the HTTP level: the chat was deleted in the DeepSeek
            // UI, the upstream session expired, or the connection dropped. None of that is the
            // account being refused, so the stale session is dropped and the completion retried
            // once on a fresh one carrying the whole prompt. One retry only: a second failure is
            // an upstream condition no third attempt fixes, and every attempt is another request
            // on this account. An auth failure never heals: the token was freshly exchanged and
            // refused, so a new session would only add two more doomed calls.
            guard.abandon().await;
            close_session(&turn, &user_token, &access_token, &guard.session.id).await;
            if let Ok(fresh) = turn.create_session(&access_token).await
                && let Ok(retry) = turn
                    .completion(&access_token, &completion(&fresh, None, &prompt))
                    .await
            {
                result = Ok(retry);
                guard.session.id = fresh;
                guard.session.created_here = true;
                guard.session.claim = SessionClaim {
                    tail: prompt.clone(),
                    pin: true,
                    ..SessionClaim::default()
                };
            }
        }
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                guard.abandon().await;
                guard.done = true;
                guard.release.release();
                let (status, message) = auth_failure(&error, &user_token);
                return Err(plain(status, message));
            }
        };

        let (enforcement, upstream) = enforcement_from_response(response).await;
        if let Some(enforcement) = enforcement {
            guard.abandon().await;
            guard.done = true;
            stealth::release_after_turn(guard.release.clone(), stealth.call_gap);
            return failure_response(Failure::enforced(&enforcement), req.stream, metrics);
        }

        let accumulator = Accumulator::new(&model);
        if !envelope.tools.is_empty() {
            return tool_path(
                req,
                guard,
                upstream,
                accumulator,
                envelope,
                model,
                options,
                metrics,
            )
            .await;
        }
        if req.stream {
            return stream_path(req, guard, upstream, accumulator, model, metrics).await;
        }
        let mut accumulator = accumulator;
        let collected = delivery::collect_to_client(upstream, &model, &mut accumulator).await;
        guard
            .finish(&Outcome::from(&accumulator), collected.is_err())
            .await;
        match collected {
            Ok(completion) => Ok(ExecResponse {
                status: 200,
                headers: http::HeaderMap::new(),
                body: ExecBody::Buffered(completion_body(req.client_format, &completion)?),
                metrics,
            }),
            Err(failure) => failure_response(failure, false, metrics),
        }
    }
}

/// Tool calling is a separate path, taken only when the client declared tools. Everything
/// before it is identical either way: same token exchange, same session, same completion.
#[allow(clippy::too_many_arguments)]
async fn tool_path(
    req: ExecRequest,
    mut guard: TurnGuard,
    upstream: UpstreamChunks,
    accumulator: Accumulator,
    envelope: Envelope,
    model: String,
    options: prompt::ModelOptions,
    metrics: Arc<ExecMetrics>,
) -> Result<ExecResponse> {
    // One nonce per request, minted once: the parser compares against it.
    let nonce = tools::tool_nonce(&envelope.tools);
    let (turn, user_token, access_token) = (
        guard.turn.clone(),
        guard.user_token.clone(),
        guard.access_token.clone(),
    );
    let model_for_repair = model.clone();
    let session = &mut guard.session;
    let reissue: Reissue<'_> = Box::new(|repair_prompt: String| {
        Box::pin(async move {
            // The session the malformed envelope arrived on is not one the next turn can
            // continue: its transcript ends in a rejected answer. The repair runs on a fresh
            // upstream session carrying the whole prompt again, and that session is the one
            // this turn settles.
            if !session.key.is_empty() && session.claim.pin {
                SESSIONS.forget(&session.key, &session.id);
            }
            close_session(&turn, &user_token, &access_token, &session.id).await;
            let fresh = turn
                .create_session(&access_token)
                .await
                .map_err(|error| error.to_string())?;
            let retry = turn
                .completion(
                    &access_token,
                    &CompletionRequest {
                        chat_session_id: fresh.clone(),
                        parent_message_id: None,
                        model_type: options.model_type,
                        prompt: repair_prompt.clone(),
                        thinking_enabled: options.thinking,
                        search_enabled: options.search,
                    },
                )
                .await
                .map_err(|error| error.to_string())?;
            let mut repaired = Accumulator::new(&model_for_repair);
            delivery::drain(body_chunks(retry), &mut repaired).await?;
            session.id = fresh;
            session.created_here = true;
            session.claim = SessionClaim {
                tail: repair_prompt,
                pin: true,
                ..SessionClaim::default()
            };
            Ok(repaired)
        })
    });
    let (accumulator, rendered) = delivery::tool_turn(
        upstream,
        ToolEnvelope {
            model: &model,
            tools: &envelope.tools,
            stream: req.stream,
        },
        accumulator,
        &nonce,
        Some(reissue),
    )
    .await;
    guard
        .finish(&Outcome::from(&accumulator), rendered.is_err())
        .await;
    let rendered = match rendered {
        Ok(rendered) => rendered,
        Err(failure) => return failure_response(failure, req.stream, metrics),
    };
    metrics.mark_ttft(req.started);
    match rendered {
        delivery::Rendered::Json(doc) => Ok(ExecResponse {
            status: 200,
            headers: http::HeaderMap::new(),
            body: ExecBody::Buffered(completion_body(req.client_format, &doc)?),
            metrics,
        }),
        delivery::Rendered::Sse(chunks) => {
            let mut sink = ChunkSink::new(req.client_format);
            let mut out = Vec::new();
            for chunk in &chunks {
                out.extend(sink.feed(chunk));
            }
            out.extend(sink.finish());
            Ok(ExecResponse {
                status: 200,
                headers: sse_headers(),
                body: ExecBody::Buffered(Bytes::from(out.concat())),
                metrics,
            })
        }
    }
}

/// An ordinary streaming turn: deltas leave as frames arrive. Nothing is committed until the first
/// frame exists, so a refusal or failure before it still carries the status the router needs; one
/// after it travels in-band (an error frame and `[DONE]`), because HTTP 200 is already on the
/// wire.
async fn stream_path(
    req: ExecRequest,
    mut guard: TurnGuard,
    upstream: UpstreamChunks,
    accumulator: Accumulator,
    model: String,
    metrics: Arc<ExecMetrics>,
) -> Result<ExecResponse> {
    let shared = Arc::new(Mutex::new(accumulator));
    let format = req.client_format;
    let started = req.started;
    let stream_metrics = metrics.clone();
    let acc = shared.clone();
    let mut frames = Box::pin(async_stream::stream! {
        let mut sink = ChunkSink::new(format);
        let inner = delivery::stream_to_client(upstream, model, acc.clone());
        futures::pin_mut!(inner);
        let mut failed = false;
        while let Some(item) = inner.next().await {
            match item {
                Ok(bytes) => {
                    stream_metrics.mark_ttft(started);
                    for frame in translate(&mut sink, format, bytes) {
                        yield Ok::<Bytes, StreamFailure>(frame);
                    }
                }
                Err(failure) => {
                    failed = true;
                    yield Err(failure);
                    break;
                }
            }
        }
        let outcome = Outcome::from(&*acc.lock());
        guard.finish(&outcome, failed).await;
    });
    // The first item decides between a status and a stream.
    let first = frames.next().await;
    let Some(first) = first else {
        return Err(plain(502, CUT_OFF_MESSAGE));
    };
    let first = match first {
        Ok(bytes) => bytes,
        Err(failure) => return failure_response(failure.failure, true, metrics),
    };
    let rest = frames;
    let body: ByteStream = Box::pin(futures::stream::once(async move { Ok(first) }).chain(
        rest.map(|item| match item {
            Ok(bytes) => Ok(bytes),
            // A failure after the first frame travels in-band.
            Err(failure) => Ok(failure.in_band),
        }),
    ));
    Ok(ExecResponse {
        status: 200,
        headers: sse_headers(),
        body: ExecBody::Stream(body),
        metrics,
    })
}

const CUT_OFF_MESSAGE: &str = delivery::CUT_OFF;

/// Chat clients take the relay's `data:` frames as they are; Claude and Responses clients get the
/// same chunks translated.
fn translate(sink: &mut ChunkSink, format: busbar_core::ClientFormat, frame: Bytes) -> Vec<Bytes> {
    if format == busbar_core::ClientFormat::Chat {
        return vec![frame];
    }
    let text = String::from_utf8_lossy(&frame);
    let Some(payload) = text.trim().strip_prefix("data: ") else {
        return vec![frame];
    };
    if payload.trim() == "[DONE]" {
        return sink.finish();
    }
    match serde_json::from_str::<Value>(payload) {
        Ok(chunk) => sink.feed(&chunk),
        Err(_) => vec![frame],
    }
}
