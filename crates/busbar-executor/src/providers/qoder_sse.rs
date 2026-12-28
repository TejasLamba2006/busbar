//! Qoder response unwrapping (Go `qoder_sse.go`; upstream `shared/qoder/sse.js`).
//!
//! Qoder's event stream is OpenAI-shaped but wrapped one level deep: every frame is an envelope
//! whose `body` holds the real chunk as a JSON *string*. This peels the envelope and re-emits
//! the inner chunk as a plain SSE frame, coalescing the finish chunk and the usage trailer.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::{
    qoder_credentials::{QoderError, error_body},
    qoder_queue_status::{envelope_body, parse_envelope},
};
use crate::json_number::json_number;

const SSE_DONE: &str = "data: [DONE]\n\n";

/// Go `qoderUsage`: the normalized usage block billing and token accounting understand.
#[derive(Clone, Debug, Default)]
pub(crate) struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cached_tokens: u64,
    pub cache_creation_tokens: u64,
    pub reasoning_tokens: u64,
    pub prompt_tokens_details: Option<Value>,
    pub completion_tokens_details: Option<Value>,
}

impl Usage {
    pub(crate) fn to_value(&self) -> Value {
        let mut usage = json!({
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "total_tokens": self.total_tokens,
        });
        for (key, value) in [
            ("cached_tokens", self.cached_tokens),
            ("cache_creation_tokens", self.cache_creation_tokens),
            ("reasoning_tokens", self.reasoning_tokens),
        ] {
            if value > 0 {
                usage[key] = json!(value);
            }
        }
        if let Some(details) = &self.prompt_tokens_details {
            usage["prompt_tokens_details"] = details.clone();
        }
        if let Some(details) = &self.completion_tokens_details {
            usage["completion_tokens_details"] = details.clone();
        }
        usage
    }
}

/// Go `qoderNumber`: the first value present as a positive number, else 0.
fn first_number(values: &[Option<&Value>]) -> u64 {
    values
        .iter()
        .flatten()
        .filter_map(|value| json_number(value))
        .find(|number| *number > 0.0)
        .map_or(0, |number| number as u64)
}

/// Go `qoderCanonicalUsage`.
pub(crate) fn canonical_usage(raw: Option<&Value>) -> Option<Usage> {
    let usage = raw?.as_object().filter(|usage| !usage.is_empty())?;
    let prompt = first_number(&[usage.get("prompt_tokens"), usage.get("input_tokens")]);
    let completion = first_number(&[usage.get("completion_tokens"), usage.get("output_tokens")]);
    if prompt == 0 && completion == 0 {
        return None;
    }
    let mut total = first_number(&[usage.get("total_tokens")]);
    if total == 0 {
        total = prompt + completion;
    }
    let mut out = Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: total,
        ..Usage::default()
    };
    let mut details: Option<Map<String, Value>> = usage
        .get("prompt_tokens_details")
        .and_then(Value::as_object)
        .cloned();
    let detail = |name: &str| details.as_ref().and_then(|details| details.get(name));
    let cached = first_number(&[
        detail("cached_tokens"),
        usage.get("cached_tokens"),
        usage.get("prompt_cache_hit_tokens"),
        usage.get("cache_read_input_tokens"),
    ]);
    let created = first_number(&[
        detail("cache_creation_tokens"),
        usage.get("cache_creation_input_tokens"),
    ]);
    if cached > 0 {
        out.cached_tokens = cached;
        details
            .get_or_insert_with(Map::new)
            .insert("cached_tokens".into(), json!(cached));
    }
    if created > 0 {
        out.cache_creation_tokens = created;
        details
            .get_or_insert_with(Map::new)
            .insert("cache_creation_tokens".into(), json!(created));
    }
    if let Some(details) = details.filter(|details| !details.is_empty()) {
        out.prompt_tokens_details = Some(Value::Object(details));
    }
    let completion_details = usage
        .get("completion_tokens_details")
        .filter(|details| details.is_object());
    out.completion_tokens_details = completion_details.cloned();
    out.reasoning_tokens = first_number(&[usage.get("reasoning_tokens")]);
    if out.reasoning_tokens == 0 {
        out.reasoning_tokens =
            first_number(&[completion_details.and_then(|details| details.get("reasoning_tokens"))]);
    }
    Some(out)
}

static BILLING_LEGACY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""code"\s*:\s*"112""#).expect("static regex"));

/// Go `qoderIsBillingBlock`: code 110 (billing daily count exceeded), 112 (quota exhausted) and
/// a `pricingUrl` field. 10605 is deliberately NOT here: it is the model-queue throttle, a
/// transient capacity signal; reporting it as billing would lock the model for minutes.
pub(crate) fn is_billing_block(inner: &str) -> bool {
    if inner.is_empty() {
        return false;
    }
    let lower = inner.to_lowercase();
    if lower.contains("pricingurl") || lower.contains("pricing_url") {
        return true;
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(inner) {
        match parsed.get("code") {
            Some(Value::String(code)) if code == "110" || code == "112" => return true,
            Some(Value::Number(code)) if matches!(code.as_f64(), Some(110.0 | 112.0)) => {
                return true;
            }
            _ => {}
        }
    }
    BILLING_LEGACY.is_match(inner)
}

/// Go `qoderFinishReason`: Qoder places it on the delta rather than the choice.
fn finish_reason(chunk: &Map<String, Value>) -> String {
    let non_empty = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let choice = chunk
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first());
    if let Some(choice) = choice {
        if let Some(reason) = non_empty(choice.get("finish_reason")) {
            return reason;
        }
        if let Some(reason) = non_empty(choice.pointer("/delta/finish_reason")) {
            return reason;
        }
    }
    non_empty(chunk.get("finish_reason")).unwrap_or_default()
}

/// Go `qoderHasValuableDelta`: whether a chunk carries anything a client should see.
fn has_valuable_delta(chunk: &Map<String, Value>) -> bool {
    let Some(delta) = chunk
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("delta"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    let text = |key: &str| {
        delta
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    };
    text("content")
        || text("reasoning_content")
        || delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty())
        || text("role")
}

/// Go `qoderCoalescer`: rewrites Qoder's frames into plain OpenAI SSE. Qoder sends an empty
/// finish chunk and then a separate `choices: []` frame carrying usage; clients read usage off
/// the finish chunk, so both are held and re-emitted as one terminal chunk.
pub(crate) struct Coalescer {
    /// Qoder reports "auto" regardless of which model served the turn.
    model: String,
    pending_finish: String,
    pending_usage: Option<Usage>,
    last_id: String,
    last_created: i64,
    finish_forwarded: bool,
    done_emitted: bool,
    out: Vec<u8>,
}

impl Coalescer {
    pub(crate) fn new(model: &str) -> Self {
        Self {
            model: if model.is_empty() {
                "qoder".into()
            } else {
                model.to_owned()
            },
            pending_finish: String::new(),
            pending_usage: None,
            last_id: String::new(),
            last_created: 0,
            finish_forwarded: false,
            done_emitted: false,
            out: Vec::new(),
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done_emitted
    }

    pub(crate) fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    /// Processes one already-split upstream line.
    pub(crate) fn handle_line(&mut self, line: &str) {
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            return;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return self.flush();
        }
        let Some(envelope) = parse_envelope(data.as_bytes()) else {
            // Not an envelope: forward it untouched so nothing is silently lost.
            return self.emit_raw(data);
        };
        let status = if envelope.status_code_value == 0 {
            200
        } else {
            envelope.status_code_value
        };
        let inner = envelope_body(envelope.body.as_ref());
        if status != 200 {
            return self.emit_error(status, &inner);
        }
        if inner.is_empty() {
            return;
        }
        self.handle_inner(&inner);
    }

    fn handle_inner(&mut self, inner: &str) {
        if inner == "[DONE]" {
            return self.flush();
        }
        let Ok(Value::Object(chunk)) = serde_json::from_str::<Value>(inner) else {
            return self.emit_raw(inner);
        };
        if let Some(id) = chunk
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            self.last_id = id.to_owned();
        }
        if let Some(created) = chunk.get("created").and_then(json_number) {
            self.last_created = created as i64;
        }
        if let Some(usage) = canonical_usage(chunk.get("usage")) {
            self.pending_usage = Some(usage);
        }
        let finish = finish_reason(&chunk);
        if has_valuable_delta(&chunk) {
            self.emit_raw(inner);
            if !finish.is_empty() {
                self.finish_forwarded = true;
                // Only worth holding the finish back when a usage trailer still has to attach.
                self.pending_finish = if self.pending_usage.is_some() {
                    finish
                } else {
                    String::new()
                };
            }
            if !self.pending_finish.is_empty() && self.pending_usage.is_some() {
                self.emit_terminal();
            }
            return;
        }
        if !finish.is_empty() {
            self.pending_finish = finish;
        }
        // Qoder orders finish before usage, so once both are in hand the terminal chunk can go
        // out without waiting for the later [DONE].
        if (!self.pending_finish.is_empty() || self.finish_forwarded)
            && self.pending_usage.is_some()
        {
            if self.pending_finish.is_empty() {
                self.pending_finish = "stop".into();
            }
            self.emit_terminal();
        }
    }

    fn emit_terminal(&mut self) {
        if self.pending_finish.is_empty() && self.pending_usage.is_none() {
            return;
        }
        let finish = if self.pending_finish.is_empty() {
            "stop".to_owned()
        } else {
            std::mem::take(&mut self.pending_finish)
        };
        let mut chunk = json!({
            "id": self.last_id,
            "object": "chat.completion.chunk",
            "created": self.last_created,
            "model": self.model,
            "choices": [{"index": 0, "delta": {}, "finish_reason": finish}],
        });
        if let Some(usage) = self.pending_usage.take() {
            chunk["usage"] = usage.to_value();
        }
        self.pending_finish.clear();
        self.emit_raw(&chunk.to_string());
    }

    /// Writes whatever is pending, then the terminal `[DONE]`.
    pub(crate) fn flush(&mut self) {
        if self.done_emitted {
            return;
        }
        if self.pending_usage.is_some()
            || (!self.pending_finish.is_empty() && !self.finish_forwarded)
        {
            self.emit_terminal();
        }
        self.emit_done();
    }

    fn emit_done(&mut self) {
        if !self.done_emitted {
            self.done_emitted = true;
            self.out.extend_from_slice(SSE_DONE.as_bytes());
        }
    }

    /// Newlines are stripped because they would terminate the frame early.
    fn emit_raw(&mut self, text: &str) {
        self.out.extend_from_slice(b"data: ");
        self.out
            .extend(text.bytes().filter(|byte| !matches!(byte, b'\r' | b'\n')));
        self.out.extend_from_slice(b"\n\n");
    }

    /// Turns a non-200 envelope into a marked error chunk. The marker is what lets the
    /// non-streaming path raise the upstream status instead of folding an error into a
    /// successful-looking answer; a billing block is reported as a quota error rather than
    /// assistant text so the client can fall back.
    fn emit_error(&mut self, status: i64, inner: &str) {
        if is_billing_block(inner) {
            let message = if inner.is_empty() {
                format!("qoder billing block ({status})")
            } else {
                inner.to_owned()
            };
            let chunk = json!({"error": {"message": message, "code": "qoder_billing_block", "status": 403, "type": "quota_error"}});
            self.emit_raw(&chunk.to_string());
            return self.emit_done();
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let message = if inner.is_empty() {
            format!("upstream status {status}")
        } else {
            inner.to_owned()
        };
        let chunk = json!({
            "id": format!("qoder-error-{}", now.as_millis()),
            "object": "chat.completion.chunk",
            "created": now.as_secs(),
            "model": self.model,
            "qoder_error": {"status": status, "message": message},
            "choices": [],
        });
        self.emit_raw(&chunk.to_string());
        self.emit_done();
    }
}

/// Go `qoderSSERewrite` over a whole in-memory stream.
#[cfg(test)]
pub(crate) fn rewrite_all(upstream: &[u8], model: &str) -> String {
    let mut coalescer = Coalescer::new(model);
    for line in String::from_utf8_lossy(upstream).lines() {
        if coalescer.done() {
            break;
        }
        coalescer.handle_line(line);
    }
    coalescer.flush();
    String::from_utf8_lossy(&coalescer.take_output()).into_owned()
}

/// Go `sseDataFrames`: the JSON payload of every `data:` frame.
pub(crate) fn data_frames(sse: &str) -> Vec<&str> {
    sse.lines()
        .filter_map(|line| line.trim().strip_prefix("data:"))
        .map(str::trim)
        .filter(|payload| !payload.is_empty() && *payload != "[DONE]")
        .collect()
}

/// Go `qoderRewoundStreamError`: surfaces a failure Qoder reported inside its always-SSE
/// response. A billing refusal keeps the 403 upstream means (so the caller reads
/// insufficient_quota and falls back); folding the marker as a completion would hand the client
/// a 200 with the error text as the answer.
pub(crate) fn rewound_stream_error(body: &str) -> Option<QoderError> {
    for frame in data_frames(body) {
        let Ok(Value::Object(chunk)) = serde_json::from_str::<Value>(frame) else {
            continue;
        };
        if let Some(Value::Object(billing)) = chunk.get("error") {
            let mut message = billing
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let mut status = first_number(&[billing.get("status")]) as u16;
            if status == 0 {
                status = 403;
            }
            if message.is_empty() {
                message = "qoder billing block".into();
            }
            return Some(QoderError::Upstream {
                status,
                body: error_body(&message, status),
            });
        }
        let Some(Value::Object(marker)) = chunk.get("qoder_error") else {
            continue;
        };
        let status = first_number(&[marker.get("status")]) as u16;
        let mut message = marker
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if message.is_empty() {
            message = "qoder upstream error".into();
        }
        return Some(QoderError::Upstream {
            status,
            body: error_body(&message, status),
        });
    }
    None
}
