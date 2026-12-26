//! Bounded continuation after a genuine upstream `finish_reason: "length"` (Go
//! `internal/proxy/stream_length_continuation.go`, issue #2713).
//!
//! Scope: single-choice Chat Completions SSE that already delivered text. The terminal frames of
//! a `length` stop are held back and ONE extra request goes to the same upstream, prefilled with
//! the delivered text. The client still gets a single terminal and a single `[DONE]`, with usage
//! that adds up both runs. Whenever the extension cannot be proven safe the held frames are
//! delivered unchanged, so the failure mode is exactly the feature-off behaviour.

use std::time::Duration;

use async_stream::stream;
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{Map, Value, json};

use crate::recovery::RecoveryStream;
use crate::sse_frame_boundary::next_event_boundary;

/// Caps the extension's output tokens.
const MAX_EXTRA_TOKENS: u64 = 2048;
/// Bounds the whole extension, measured from the moment it starts.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Caps the bytes held back and the bytes drained from the extension.
const MAX_HELD_BYTES: usize = 64 * 1024;
/// The smallest echoed seam a continuation must show before it is accepted as a resume rather
/// than a suspected restart.
const MIN_OVERLAP_CHARS: usize = 8;
/// Stops parsing an event with no boundary.
const MAX_UNTERMINATED_EVENT_BYTES: usize = 1024 * 1024;

/// A request the continuation may serve.
pub(crate) struct Eligible {
    /// The smallest output limit the client itself put on the request; `None` when it set none.
    pub client_limit: Option<u64>,
}

/// Go `LengthContinuationEligible`: Chat Completions, one choice, no audio, no linked session.
pub(crate) fn eligible(body: &Value) -> Option<Eligible> {
    let request = body.as_object()?;
    if !request
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| !messages.is_empty())
    {
        return None;
    }
    if let Some(n) = request.get("n").filter(|n| !n.is_null())
        && n.as_f64() != Some(1.0)
    {
        return None;
    }
    if request.get("audio").is_some_and(|audio| !audio.is_null()) {
        return None;
    }
    for key in ["previous_response_id", "conversation", "session_id", "thread_id"] {
        if request
            .get(key)
            .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
        {
            return None;
        }
    }
    let client_limit = ["max_completion_tokens", "max_tokens", "max_output_tokens"]
        .iter()
        .filter_map(|key| request.get(*key)?.as_f64())
        .filter(|limit| *limit >= 1.0)
        .map(|limit| limit as u64)
        .min();
    Some(Eligible { client_limit })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Scan,
    Held,
    Pass,
}

/// The state the relayed events fold into.
#[derive(Default)]
struct Fold {
    text: String,
    tool: bool,
    refusal: bool,
    multi_choice: bool,
    finish_reason: String,
    usage: Option<Map<String, Value>>,
}

impl Fold {
    fn event(&mut self, frame: &Value) {
        if let Some(usage) = frame.get("usage").and_then(Value::as_object) {
            self.usage = Some(usage.clone());
        }
        let Some(choices) = frame.get("choices").and_then(Value::as_array) else {
            return;
        };
        for choice in choices.iter().filter_map(Value::as_object) {
            if choice
                .get("index")
                .and_then(Value::as_f64)
                .is_some_and(|index| index != 0.0)
            {
                self.multi_choice = true;
                continue;
            }
            if let Some(delta) = choice.get("delta").and_then(Value::as_object) {
                if let Some(content) = delta.get("content").and_then(Value::as_str) {
                    self.text.push_str(content);
                }
                if delta
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|calls| !calls.is_empty())
                    || delta.get("function_call").is_some_and(|call| !call.is_null())
                {
                    self.tool = true;
                }
                if delta
                    .get("refusal")
                    .and_then(Value::as_str)
                    .is_some_and(|refusal| !refusal.is_empty())
                {
                    self.refusal = true;
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                self.finish_reason = reason.to_owned();
            }
        }
    }
}

/// Go `parseSSEEvent`: `(done, frame)` of one event; `[DONE]` sets done, anything else parses as a
/// JSON object when it can.
fn parse_event(raw: &[u8]) -> (bool, Option<Value>) {
    let text = String::from_utf8_lossy(raw);
    let mut payload = String::new();
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r').trim_start_matches([' ', '\t']);
        if let Some(data) = line.strip_prefix("data:") {
            payload.push_str(data.trim());
            payload.push('\n');
        }
    }
    let payload = payload.trim();
    if payload.is_empty() {
        return (false, None);
    }
    if payload == "[DONE]" {
        return (true, None);
    }
    match serde_json::from_str::<Value>(payload) {
        Ok(frame @ Value::Object(_)) => (false, Some(frame)),
        _ => (false, None),
    }
}

fn first_finish_reason(frame: Option<&Value>) -> &str {
    frame
        .and_then(|frame| frame.pointer("/choices/0/finish_reason"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Go `sumUsage`: `b`'s numeric fields added onto `a`; nested objects merge recursively.
fn sum_usage(a: &Map<String, Value>, b: &Map<String, Value>) -> Map<String, Value> {
    let mut out = a.clone();
    for (key, value) in b {
        let Some(current) = out.get(key) else {
            out.insert(key.clone(), value.clone());
            continue;
        };
        let merged = match (current, value) {
            (Value::Number(left), Value::Number(right)) => match (left.as_i64(), right.as_i64()) {
                (Some(left), Some(right)) => Some(json!(left + right)),
                _ => Some(json!(left.as_f64().unwrap_or_default() + right.as_f64().unwrap_or_default())),
            },
            (Value::Object(left), Value::Object(right)) => Some(Value::Object(sum_usage(left, right))),
            _ => None,
        };
        if let Some(merged) = merged {
            out.insert(key.clone(), merged);
        }
    }
    out
}

/// Go `trimContinuationOverlap`: strips the longest leading run of `continuation` that duplicates a
/// trailing run of `emitted` (a model re-emitting its last tokens), bounded to a 512-char seam.
/// Returns the suffix and the overlap length.
fn trim_overlap<'a>(emitted: &str, continuation: &'a str) -> (&'a str, usize) {
    if continuation.is_empty() {
        return ("", 0);
    }
    if emitted.is_empty() {
        return (continuation, 0);
    }
    let emitted: Vec<char> = emitted.chars().collect();
    let echoed: Vec<char> = continuation.chars().collect();
    for k in (1..=emitted.len().min(echoed.len()).min(512)).rev() {
        if emitted[emitted.len() - k..] == echoed[..k] {
            let skip = continuation
                .char_indices()
                .nth(k)
                .map_or(continuation.len(), |(index, _)| index);
            return (&continuation[skip..], k);
        }
    }
    (continuation, 0)
}

/// Go `buildContinuationBody`: the delivered text prefilled as an assistant turn, the extension's
/// output bounded. A limit key the request already carries is overwritten, never extended.
fn continuation_body(body: &Value, delivered: &str, extra_cap: u64) -> Option<Vec<u8>> {
    let mut request = body.as_object()?.clone();
    let messages = request.get_mut("messages")?.as_array_mut()?;
    if messages.is_empty() {
        return None;
    }
    if !delivered.is_empty() {
        messages.push(json!({"role": "assistant", "content": delivered}));
    }
    request.insert("stream".into(), Value::Bool(true));
    let key = if request.contains_key("max_completion_tokens") {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    request.insert(key.into(), json!(extra_cap));
    crate::marshal_stable::marshal_stable(&Value::Object(request)).ok()
}

/// Go `buildSuccessFrames`: the frames that replace the held terminal when the extension was
/// accepted: the length event's own delta, the suffix, one terminal carrying the summed usage, and
/// `[DONE]` when one was due.
fn success_frames(
    length_frame: Option<&Value>,
    suffix: &str,
    finish_reason: &str,
    base_usage: Option<&Map<String, Value>>,
    extension_usage: Option<&Map<String, Value>>,
    saw_done: bool,
) -> Vec<u8> {
    let identity: Map<String, Value> = length_frame
        .and_then(Value::as_object)
        .map(|frame| {
            frame
                .iter()
                .filter(|(key, _)| *key != "choices" && *key != "usage")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    let usage_inline = length_frame
        .and_then(|frame| frame.get("usage"))
        .is_some_and(Value::is_object);
    let combined = match (base_usage, extension_usage) {
        (Some(base), Some(extension)) => Some(sum_usage(base, extension)),
        (base, _) => base.cloned(),
    };
    let mut out = Vec::new();
    let mut emit = |frame: Value| {
        if let Ok(bytes) = crate::marshal_stable::marshal_stable(&frame) {
            out.extend_from_slice(b"data: ");
            out.extend_from_slice(&bytes);
            out.extend_from_slice(b"\n\n");
        }
    };
    if let Some(delta) = length_frame
        .and_then(|frame| frame.pointer("/choices/0/delta"))
        .and_then(Value::as_object)
        .filter(|delta| !delta.is_empty())
    {
        emit(json!({"choices": [{"index": 0, "delta": delta}]}));
    }
    if !suffix.is_empty() {
        emit(json!({"choices": [{"index": 0, "delta": {"content": suffix}}]}));
    }
    let mut terminal = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason}]});
    for (key, value) in &identity {
        terminal[key] = value.clone();
    }
    if usage_inline && let Some(usage) = &combined {
        terminal["usage"] = Value::Object(usage.clone());
    }
    emit(terminal);
    if !usage_inline && let Some(usage) = &combined {
        let mut frame = json!({"choices": []});
        for (key, value) in &identity {
            frame[key] = value.clone();
        }
        frame["usage"] = Value::Object(usage.clone());
        emit(frame);
    }
    if saw_done {
        out.extend_from_slice(b"data: [DONE]\n\n");
    }
    out
}

/// What the one extension request produced.
struct Extension {
    raw: Vec<u8>,
    done: bool,
    overflow: bool,
}

/// Opens the extension and reads it fully and bounded; stops at `[DONE]`, end of stream, an error
/// or the byte cap. `None` when the request failed or the upstream refused it.
async fn run_extension(reopen: &reqwest::RequestBuilder, body: Vec<u8>) -> Option<Result<Extension, ()>> {
    let response = reopen.try_clone()?.body(body).send().await.ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let mut chunks = response.bytes_stream();
    let mut raw: Vec<u8> = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let Ok(chunk) = chunk else {
            return Some(Err(()));
        };
        raw.extend_from_slice(&chunk);
        let text = String::from_utf8_lossy(&raw);
        if text.contains("data: [DONE]") || text.contains("data:[DONE]") {
            return Some(Ok(Extension { raw, done: true, overflow: false }));
        }
        if raw.len() > MAX_HELD_BYTES {
            return Some(Ok(Extension { raw, done: false, overflow: true }));
        }
    }
    Some(Ok(Extension { raw, done: false, overflow: false }))
}

/// Go `foldExtension`: the drained extension folded over its complete events only; an event cut
/// before its blank line was never a delivered event.
fn fold_extension(raw: &[u8]) -> Fold {
    let mut fold = Fold::default();
    let mut rest = raw;
    while let Some(end) = next_event_boundary(rest) {
        let (_, frame) = parse_event(&rest[..end]);
        rest = &rest[end..];
        if let Some(frame) = frame {
            fold.event(&frame);
        }
    }
    fold
}

struct Relay {
    body: Value,
    client_limit: Option<u64>,
    reopen: reqwest::RequestBuilder,
    pending: Vec<u8>,
    mode: Mode,
    held: Vec<Vec<u8>>,
    held_bytes: usize,
    fold: Fold,
    saw_done: bool,
}

impl Relay {
    /// Splits complete events off the pending tail and consumes them; returns what to relay now.
    fn drain(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(end) = next_event_boundary(&self.pending) {
            let event: Vec<u8> = self.pending.drain(..end).collect();
            out.extend(self.consume(&event));
        }
        if self.mode == Mode::Scan && self.pending.len() > MAX_UNTERMINATED_EVENT_BYTES {
            self.mode = Mode::Pass;
        }
        if self.mode == Mode::Pass && !self.pending.is_empty() {
            out.append(&mut self.pending);
        }
        if self.mode == Mode::Held && self.held_bytes + self.pending.len() > MAX_HELD_BYTES {
            out.extend(self.abandon());
            out.append(&mut self.pending);
        }
        out
    }

    /// Folds one complete event and returns the bytes to relay now.
    fn consume(&mut self, raw: &[u8]) -> Vec<u8> {
        if self.mode == Mode::Pass {
            return raw.to_vec();
        }
        let (done, frame) = parse_event(raw);
        if self.mode == Mode::Held {
            self.held.push(raw.to_vec());
            self.held_bytes += raw.len();
            self.saw_done |= done;
            if let Some(usage) = frame
                .as_ref()
                .and_then(|frame| frame.get("usage"))
                .and_then(Value::as_object)
            {
                self.fold.usage = Some(usage.clone());
            }
            return if self.held_bytes <= MAX_HELD_BYTES { Vec::new() } else { self.abandon() };
        }
        if let Some(frame) = &frame {
            self.fold.event(frame);
        }
        let reason = first_finish_reason(frame.as_ref());
        if reason == "length" && self.may_continue() {
            self.mode = Mode::Held;
            self.held = vec![raw.to_vec()];
            self.held_bytes = raw.len();
            return if self.held_bytes > MAX_HELD_BYTES { self.abandon() } else { Vec::new() };
        }
        if !reason.is_empty() {
            self.mode = Mode::Pass;
        }
        raw.to_vec()
    }

    /// Releases the held frames unchanged and passes everything after.
    fn abandon(&mut self) -> Vec<u8> {
        self.mode = Mode::Pass;
        tracing::info!("length continuation: held-byte cap reached, releasing frames unchanged");
        let out = self.held_verbatim();
        self.held.clear();
        self.held_bytes = 0;
        out
    }

    fn held_verbatim(&self) -> Vec<u8> {
        self.held.concat()
    }

    /// Text was delivered, no tool call, no refusal, single choice.
    fn may_continue(&self) -> bool {
        !self.fold.text.is_empty() && !self.fold.tool && !self.fold.refusal && !self.fold.multi_choice
    }

    /// The extra output tokens the extension may use, or 0 when the client's own limit is spent
    /// or its usage unknown.
    fn extra_token_cap(&self) -> u64 {
        let Some(limit) = self.client_limit else {
            return MAX_EXTRA_TOKENS;
        };
        let Some(used) = self
            .fold
            .usage
            .as_ref()
            .and_then(|usage| usage.get("completion_tokens"))
            .and_then(Value::as_f64)
        else {
            return 0;
        };
        MAX_EXTRA_TOKENS.min(limit.saturating_sub(used as u64))
    }

    /// Runs the one extension and returns what the client still has to receive: the replacement
    /// frames on success, the held frames verbatim on every failure.
    async fn settle(&mut self) -> Vec<u8> {
        let held = self.held_verbatim();
        let extra_cap = self.extra_token_cap();
        if extra_cap == 0 {
            tracing::info!("length continuation: skipped, client limit spent");
            return held;
        }
        let Some(body) = continuation_body(&self.body, &self.fold.text, extra_cap) else {
            tracing::info!("length continuation: skipped, request not continuable");
            return held;
        };
        tracing::info!(cap = extra_cap, "length continuation: extending length stop");
        let Ok(Some(extension)) = tokio::time::timeout(TIMEOUT, run_extension(&self.reopen, body)).await
        else {
            tracing::info!("length continuation: extension request failed");
            return held;
        };
        let Ok(Extension { raw, done, overflow }) = extension else {
            tracing::info!("length continuation: extension unusable: stream-error");
            return held;
        };
        if overflow {
            tracing::info!("length continuation: extension unusable: overflow");
            return held;
        }
        let extension = fold_extension(&raw);
        let (suffix, overlap) = trim_overlap(&self.fold.text, &extension.text);
        let reason = extension.finish_reason.as_str();
        let rejected = if extension.multi_choice || extension.tool || extension.refusal {
            Some("unsafe-content")
        } else if extension.text.is_empty() {
            Some("empty")
        } else if reason.is_empty() {
            Some("no-terminal")
        } else if reason == "tool_calls" || reason == "function_call" {
            Some("unsafe-content")
        } else if overlap < MIN_OVERLAP_CHARS {
            Some("uncertain-seam")
        } else if suffix.trim().is_empty() {
            Some("no-suffix")
        } else {
            None
        };
        if let Some(why) = rejected {
            tracing::info!(reason = why, "length continuation: extension rejected");
            return held;
        }
        let length_frame = self.held.first().and_then(|event| parse_event(event).1);
        tracing::info!(suffix_chars = suffix.chars().count(), "length continuation: extended");
        success_frames(
            length_frame.as_ref(),
            suffix,
            reason,
            self.fold.usage.as_ref(),
            extension.usage.as_ref(),
            self.saw_done || done,
        )
    }

    /// Ends the relay: flushes the unfinished tail, settling a held terminal.
    async fn finish(&mut self) -> Vec<u8> {
        let mut tail = std::mem::take(&mut self.pending);
        if self.mode != Mode::Held {
            return tail;
        }
        if self.held_bytes + tail.len() > MAX_HELD_BYTES {
            let mut out = self.abandon();
            out.append(&mut tail);
            return out;
        }
        if !tail.is_empty() {
            self.held_bytes += tail.len();
            self.held.push(tail);
        }
        self.settle().await
    }
}

/// Wraps an upstream chat SSE stream: everything before the terminal passes through untouched, a
/// `length` terminal is held and settled with one bounded continuation request built from
/// `reopen` (the request that opened `upstream`) and the wire `body` it carried.
pub(crate) fn extend_stream(
    upstream: RecoveryStream,
    reopen: reqwest::RequestBuilder,
    body: Value,
    client_limit: Option<u64>,
) -> RecoveryStream {
    let mut relay = Relay {
        body,
        client_limit,
        reopen,
        pending: Vec::new(),
        mode: Mode::Scan,
        held: Vec::new(),
        held_bytes: 0,
        fold: Fold::default(),
        saw_done: false,
    };
    let mut upstream = upstream;
    Box::pin(stream! {
        loop {
            match upstream.next().await {
                Some(Ok(chunk)) => {
                    relay.pending.extend_from_slice(&chunk);
                    let out = relay.drain();
                    if !out.is_empty() {
                        yield Ok(Bytes::from(out));
                    }
                    if relay.mode == Mode::Held && relay.saw_done {
                        let out = relay.settle().await;
                        yield Ok(Bytes::from(out));
                        break;
                    }
                }
                Some(Err(error)) => {
                    let out = relay.finish().await;
                    if !out.is_empty() {
                        yield Ok(Bytes::from(out));
                    }
                    yield Err(error);
                    break;
                }
                None => {
                    let out = relay.finish().await;
                    if !out.is_empty() {
                        yield Ok(Bytes::from(out));
                    }
                    break;
                }
            }
        }
    })
}
