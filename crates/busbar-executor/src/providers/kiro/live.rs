//! Kiro's reply, decoded and delivered as it arrives (Go `handleKiroStream`,
//! `handleKiroNonStream`, `kiroCRStream`).
//!
//! Two upstream dialects feed one delivery path: the legacy AWS EventStream and the CreateResponse
//! `/v1/responses` SSE. Each decodes into OpenAI chat chunks; the chunks are written to the client
//! in its own wire format the moment they exist, or folded into one document for a client that
//! did not ask for a stream.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Arc;

use async_stream::try_stream;
use bytes::Bytes;
use busbar_core::sse::SseParser;
use busbar_core::{Error, Result, Usage};
use busbar_providers::errors::{EventStreamError, EventStreamReader};
use serde_json::{Map, Value, json};

use super::{ToolCall, normalize};
use crate::providers::chat_client::{ClientWire, chunk, client_document};
use crate::{ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse};

/// Decodes upstream bytes into OpenAI chat chunks.
pub(super) trait ChunkSource: Send {
    /// The chunks the bytes complete; a trailing partial frame waits for more.
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Value>>;
    /// The chunks that end the turn, once the upstream body ended.
    fn finish(&mut self) -> Vec<Value>;
    /// The upstream reached its own terminal event: nothing after it is read.
    fn is_done(&self) -> bool {
        false
    }
    /// The upstream ended in the middle of a frame.
    fn truncated(&self) -> bool {
        false
    }
    fn usage(&self) -> Usage;
}

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

fn now_nanos() -> i64 {
    chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
}

/// Go `kiroIntegrityGateEnabled`, inverted: the gate holds tool calls unless the toggle says off.
fn gate_off_for(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "off" | "0" | "false" | "no" | "disabled"
    )
}

fn gate_is_off() -> bool {
    std::env::var("KIRO_INTEGRITY_GATE").is_ok_and(|value| gate_off_for(&value))
}

// ---- legacy EventStream ----

/// Kiro's AWS EventStream as chat chunks. Tool calls arrive fragmented across frames and are held
/// to the end of the turn unless the integrity gate is off.
pub(super) struct EventSource {
    id: String,
    created: i64,
    model: String,
    window: u64,
    gate_off: bool,
    buf: Vec<u8>,
    content_len: usize,
    tools: Vec<ToolCall>,
    emitted: Vec<bool>,
    context_pct: f64,
    credits: f64,
    credit_unit: String,
}

impl EventSource {
    pub(super) fn new(model: &str) -> Self {
        let window =
            busbar_providers::caps::get_capabilities_for_model("kiro", &normalize::clean_model(model))
                .context_window;
        Self {
            id: format!("chatcmpl-{}", now_nanos()),
            created: now_unix(),
            model: model.to_owned(),
            window: window as u64,
            gate_off: gate_is_off(),
            buf: Vec::new(),
            content_len: 0,
            tools: Vec::new(),
            emitted: Vec::new(),
            context_pct: 0.0,
            credits: 0.0,
            credit_unit: String::new(),
        }
    }

    fn delta(&self, delta: Value, finish: Option<&str>) -> Value {
        chunk(&self.id, self.created, &self.model, delta, finish)
    }

    fn frame(&mut self, event: &str, payload: &[u8], out: &mut Vec<Value>) {
        let Ok(payload) = serde_json::from_slice::<Value>(payload) else {
            return;
        };
        match event {
            "assistantResponseEvent" => {
                let text = payload["content"].as_str().unwrap_or_default();
                if !text.is_empty() {
                    self.content_len += text.len();
                    out.push(self.delta(json!({"content": text}), None));
                }
            }
            "reasoningContentEvent" => {
                let text = payload["text"].as_str().unwrap_or_default();
                if !text.is_empty() {
                    out.push(self.delta(json!({"reasoning_content": text}), None));
                }
            }
            "toolUseEvent" => {
                let items = match payload {
                    Value::Array(items) => items,
                    other => vec![other],
                };
                for item in items {
                    self.tool_fragment(&item, out);
                }
            }
            "meteringEvent" => {
                // Kiro bills in credits, not tokens; the only real cost figure it sends.
                self.credits += payload["usage"].as_f64().unwrap_or_default();
                if let Some(unit) = payload["unit"].as_str() {
                    self.credit_unit = unit.to_owned();
                }
            }
            "contextUsageEvent" => {
                // The share of the model's context window this turn filled: the only input-size
                // figure Kiro reports (no token counts, no cache counts).
                self.context_pct = payload["contextUsagePercentage"]
                    .as_f64()
                    .unwrap_or(self.context_pct);
            }
            _ => {}
        }
    }

    /// One fragment of a tool call: the first carries the id and name, later ones slices of the
    /// JSON arguments under `input`.
    fn tool_fragment(&mut self, item: &Value, out: &mut Vec<Value>) {
        let id = item["toolUseId"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("call_{}_{}", self.created, self.tools.len() + 1));
        let existing = self.tools.iter().position(|call| call.id == id);
        let name = item["name"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| existing.map(|index| self.tools[index].name.clone()));
        let Some(name) = name else {
            return;
        };
        let fragment = match item.get("input") {
            Some(Value::String(text)) => text.clone(),
            Some(input @ (Value::Object(_) | Value::Array(_))) => input.to_string(),
            _ => String::new(),
        };
        let fresh = existing.is_none();
        let index = match existing {
            Some(index) => {
                self.tools[index].arguments.push_str(&fragment);
                index
            }
            None => {
                let index = self.tools.len();
                self.tools.push(ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: fragment.clone(),
                    index,
                });
                self.emitted.push(false);
                index
            }
        };
        if !self.gate_off {
            return;
        }
        // Gate off: the client assembles the arguments itself, so each fragment goes out as it lands.
        let mut call = json!({"index": index, "function": {"arguments": fragment}});
        if fresh {
            call["id"] = json!(id);
            call["type"] = json!("function");
            call["function"]["name"] = json!(name);
        }
        self.emitted[index] = true;
        out.push(self.delta(json!({"tool_calls": [call]}), None));
    }
}

impl ChunkSource for EventSource {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Value>> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut pos = 0;
        loop {
            let (frame, used) = {
                let mut cursor = Cursor::new(&self.buf[pos..]);
                let frame = EventStreamReader::new(&mut cursor).read_frame();
                (frame, cursor.position() as usize)
            };
            let frame = match frame {
                Ok(Some(frame)) => frame,
                Ok(None) | Err(EventStreamError::Truncated) => break,
                Err(error) => {
                    self.buf.clear();
                    return Err(Error::Transport(error.to_string()));
                }
            };
            pos += used;
            let event = frame
                .headers
                .get(":event-type")
                .cloned()
                .unwrap_or_default();
            self.frame(&event, &frame.payload, &mut out);
        }
        self.buf.drain(..pos);
        Ok(out)
    }

    fn finish(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        // Tool calls are only complete once the stream ends.
        for index in 0..self.tools.len() {
            if self.emitted[index] {
                continue;
            }
            let call = &self.tools[index];
            let arguments = match call.arguments.trim() {
                "" => "{}",
                arguments => arguments,
            };
            let delta = json!({"tool_calls": [{
                "index": call.index,
                "id": call.id,
                "type": "function",
                "function": {"name": call.name, "arguments": arguments},
            }]});
            out.push(self.delta(delta, None));
        }
        let reason = if self.tools.is_empty() { "stop" } else { "tool_calls" };
        out.push(self.delta(json!({}), Some(reason)));
        if self.credits > 0.0 {
            tracing::info!(
                credits = self.credits,
                unit = %self.credit_unit,
                context_pct = self.context_pct,
                "kiro metering"
            );
        }
        out
    }

    fn truncated(&self) -> bool {
        !self.buf.is_empty()
    }

    /// Kiro reports no token counts: `contextUsagePercentage` of the model's window is the
    /// closest real input figure (0 leaves the body-size estimate to the caller).
    fn usage(&self) -> Usage {
        let prompt = if self.window > 0 && self.context_pct > 0.0 {
            (self.context_pct / 100.0 * self.window as f64) as u64
        } else {
            0
        };
        Usage {
            prompt_tokens: prompt,
            completion_tokens: (self.content_len / 4) as u64,
            ..Usage::default()
        }
    }
}

// ---- CreateResponse ----

/// The `/v1/responses` events of Kiro's CreateResponse API as chat chunks.
pub(super) struct CreateSource {
    parser: SseParser,
    id: String,
    created: i64,
    model: String,
    emitted_role: bool,
    tool_index: i64,
    current_call: String,
    open_calls: Vec<String>,
    argued_calls: Vec<String>,
    has_tools: bool,
    stopped: bool,
    usage: Usage,
}

impl CreateSource {
    pub(super) fn new(model: &str) -> Self {
        Self {
            parser: SseParser::new(),
            id: format!("chatcmpl-cr-{}", chrono::Utc::now().timestamp_millis()),
            created: now_unix(),
            model: model.to_owned(),
            emitted_role: false,
            tool_index: 0,
            current_call: String::new(),
            open_calls: Vec::new(),
            argued_calls: Vec::new(),
            has_tools: false,
            stopped: false,
            usage: Usage::default(),
        }
    }

    fn delta(&self, delta: Value, finish: Option<&str>, usage: Option<Value>) -> Value {
        let mut out = chunk(&self.id, self.created, &self.model, delta, finish);
        if let Some(usage) = usage {
            out["usage"] = usage;
        }
        out
    }

    fn text(&mut self, text: &str, out: &mut Vec<Value>) {
        let delta = if self.emitted_role {
            json!({"content": text})
        } else {
            self.emitted_role = true;
            json!({"role": "assistant", "content": text})
        };
        out.push(self.delta(delta, None, None));
    }

    fn call_id(item: &Value) -> String {
        item["call_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .or_else(|| item["id"].as_str())
            .unwrap_or_default()
            .to_owned()
    }

    fn process(&mut self, event: &Value, out: &mut Vec<Value>) {
        let kind = event["type"].as_str().unwrap_or_default();
        let delta = event["delta"].as_str().unwrap_or_default();
        match kind {
            "response.output_text.delta" | "response.refusal.delta" if !delta.is_empty() => {
                self.text(delta, out);
            }
            "response.reasoning_text.delta" | "response.reasoning.delta" if !delta.is_empty() => {
                let payload = if self.emitted_role {
                    json!({"reasoning_content": delta})
                } else {
                    self.emitted_role = true;
                    json!({"role": "assistant", "reasoning_content": delta})
                };
                out.push(self.delta(payload, None, None));
            }
            "response.refusal.done" => {
                if let Some(refusal) = event["refusal"].as_str().filter(|text| !text.is_empty()) {
                    out.push(self.delta(json!({"content": refusal}), None, None));
                }
            }
            "response.output_item.added" if event["item"]["type"] == "function_call" => {
                let item = &event["item"];
                let call_id = Self::call_id(item);
                self.current_call.clone_from(&call_id);
                self.open_calls.push(call_id.clone());
                self.has_tools = true;
                self.tool_index += 1;
                let call = json!({
                    "index": self.tool_index,
                    "id": call_id,
                    "type": "function",
                    "function": {"name": item["name"].as_str().unwrap_or_default(), "arguments": ""},
                });
                out.push(self.delta(json!({"tool_calls": [call]}), None, None));
                self.emitted_role = true;
            }
            "response.function_call_arguments.delta" if !delta.is_empty() => {
                if !self.current_call.is_empty() && !self.argued_calls.contains(&self.current_call)
                {
                    self.argued_calls.push(self.current_call.clone());
                }
                let call = json!({"index": self.tool_index, "function": {"arguments": delta}});
                out.push(self.delta(json!({"tool_calls": [call]}), None, None));
            }
            "response.output_item.done" if event["item"]["type"] == "function_call" => {
                let item = &event["item"];
                let call_id = Self::call_id(item);
                if let Some(open) = self.open_calls.iter().position(|id| *id == call_id) {
                    self.open_calls.remove(open);
                    if !self.argued_calls.contains(&call_id)
                        && let Some(arguments) =
                            item["arguments"].as_str().filter(|text| !text.is_empty())
                    {
                        let call =
                            json!({"index": self.tool_index, "function": {"arguments": arguments}});
                        out.push(self.delta(json!({"tool_calls": [call]}), None, None));
                    }
                }
            }
            "response.completed" | "response.incomplete" => self.completion(kind, event, out),
            "error" | "response.failed" => {
                let detail = if kind == "error" {
                    event["error"].clone()
                } else {
                    event["response"]["error"].clone()
                };
                let detail = if detail.is_null() { json!({}) } else { detail };
                out.push(json!({"error": detail}));
                self.stopped = true;
            }
            _ => {}
        }
    }

    fn completion(&mut self, kind: &str, event: &Value, out: &mut Vec<Value>) {
        let response = &event["response"];
        let incomplete = kind == "response.incomplete" || response["status"] == "incomplete";
        let mut finish = if self.has_tools { "tool_calls" } else { "stop" };
        if incomplete {
            match response["incomplete_details"]["reason"].as_str() {
                Some("max_output_tokens" | "compaction_required_for_model_handoff") => {
                    finish = "length";
                }
                Some("content_filter") => finish = "content_filter",
                _ => {}
            }
        }
        let usage = response.get("usage").filter(|usage| usage.is_object()).map(|usage| {
            let count = |key: &str| usage[key].as_f64().unwrap_or_default() as u64;
            let (input, output) = (count("input_tokens"), count("output_tokens"));
            self.usage = Usage {
                prompt_tokens: input,
                completion_tokens: output,
                ..Usage::default()
            };
            json!({"prompt_tokens": input, "completion_tokens": output, "total_tokens": input + output})
        });
        out.push(self.delta(json!({}), Some(finish), usage));
    }
}

impl ChunkSource for CreateSource {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for event in self.parser.push(bytes) {
            if self.stopped {
                break;
            }
            if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                self.process(&value, &mut out);
            }
        }
        Ok(out)
    }

    fn finish(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        for event in self.parser.finish() {
            if self.stopped {
                break;
            }
            if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                self.process(&value, &mut out);
            }
        }
        out
    }

    fn is_done(&self) -> bool {
        self.stopped
    }

    fn usage(&self) -> Usage {
        self.usage
    }
}

// ---- delivery ----

fn has_output(chunk: &Value) -> bool {
    chunk["choices"][0]["delta"]
        .as_object()
        .is_some_and(|delta| !delta.is_empty())
}

fn message_of(error: &Value) -> String {
    error["message"]
        .as_str()
        .map_or_else(|| error.to_string(), str::to_owned)
}

/// Answers a successful Kiro reply: a live stream for a client that asked for one, one document
/// for a client that did not.
pub(super) async fn deliver(
    response: reqwest::Response,
    req: &ExecRequest,
    mut source: Box<dyn ChunkSource>,
    metrics: Arc<ExecMetrics>,
) -> Result<ExecResponse> {
    let status = response.status().as_u16();
    let mut headers = response.headers().clone();
    for name in [
        http::header::CONTENT_LENGTH,
        http::header::CONTENT_ENCODING,
        http::header::TRANSFER_ENCODING,
    ] {
        headers.remove(name);
    }
    let idle = crate::executors::provider_stall_timeout(req);
    let first = crate::stall::DEFAULT_FIRST_EVENT_TIMEOUT.min(idle);
    let started = req.started;
    let client = req.client_format;
    let model = req.model.clone();
    let stream_metrics = metrics.clone();
    let mut upstream = Box::pin(response.bytes_stream());
    if !req.stream {
        let mut chunks = Vec::new();
        let mut seen_bytes = false;
        loop {
            let timeout = if seen_bytes { idle } else { first };
            let Some(bytes) = crate::stall::next_chunk(&mut upstream, timeout).await? else {
                break;
            };
            seen_bytes = true;
            metrics.mark_ttft(started);
            chunks.extend(source.push(&bytes)?);
            if source.is_done() {
                break;
            }
        }
        if source.truncated() {
            return Err(Error::Transport(EventStreamError::Truncated.to_string()));
        }
        chunks.extend(source.finish());
        let completion = fold(&chunks, &model, source.usage())?;
        metrics.set_usage(source.usage());
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
        return Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&client_document(
                completion, client,
            )?)?)),
            metrics,
        });
    }
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    let stream: ByteStream = Box::pin(try_stream! {
        let mut wire = ClientWire::new(client);
        let mut seen_bytes = false;
        let mut failure: Option<Error> = None;
        'read: loop {
            let timeout = if seen_bytes { idle } else { first };
            let bytes = match crate::stall::next_chunk(&mut upstream, timeout).await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            };
            seen_bytes = true;
            let chunks = match source.push(&bytes) {
                Ok(chunks) => chunks,
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            };
            for decoded in chunks {
                if let Some(error) = decoded.get("error") {
                    stream_metrics.set_usage(source.usage());
                    yield wire.error(502, &message_of(error));
                    return;
                }
                if has_output(&decoded) {
                    stream_metrics.mark_ttft(started);
                }
                for frame in wire.chunk(&decoded) {
                    yield frame;
                }
            }
            if source.is_done() {
                break 'read;
            }
        }
        if failure.is_none() && source.truncated() {
            failure = Some(Error::Transport(EventStreamError::Truncated.to_string()));
        }
        // The turn is closed the way Go closes it even when the read failed: the tool calls
        // gathered so far, the finish chunk, then the terminal frame.
        for decoded in source.finish() {
            if let Some(error) = decoded.get("error") {
                yield wire.error(502, &message_of(error));
                return;
            }
            for frame in wire.chunk(&decoded) {
                yield frame;
            }
        }
        for frame in wire.close() {
            yield frame;
        }
        stream_metrics.set_usage(source.usage());
        if let Some(error) = failure {
            Err(error)?;
        }
    });
    Ok(ExecResponse {
        status,
        headers,
        body: ExecBody::Stream(stream),
        metrics,
    })
}

/// Folds chat chunks into one chat completion (Go `sseToOpenAIJSON`).
pub(super) fn fold(chunks: &[Value], model: &str, usage: Usage) -> Result<Value> {
    let Some(first) = chunks.iter().find(|chunk| chunk.get("choices").is_some()) else {
        if let Some(error) = chunks.iter().find_map(|chunk| chunk.get("error")) {
            return Err(Error::Upstream {
                status: 502,
                body: json!({"error": error}).to_string(),
            });
        }
        return Err(crate::sse_inband::upstream_failure(
            502,
            "upstream event stream carried no completion chunk",
        ));
    };
    let (mut content, mut reasoning) = (String::new(), String::new());
    let mut calls: BTreeMap<i64, ToolCall> = BTreeMap::new();
    let mut finish = "stop".to_owned();
    for chunk in chunks {
        if let Some(error) = chunk.get("error") {
            return Err(Error::Upstream {
                status: 502,
                body: json!({"error": error}).to_string(),
            });
        }
        let Some(choice) = chunk["choices"].get(0) else {
            continue;
        };
        let delta = &choice["delta"];
        content.push_str(delta["content"].as_str().unwrap_or_default());
        reasoning.push_str(delta["reasoning_content"].as_str().unwrap_or_default());
        if let Some(reason) = choice["finish_reason"].as_str() {
            finish = reason.to_owned();
        }
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            let index = call["index"].as_i64().unwrap_or_default();
            let entry = calls.entry(index).or_insert_with(|| ToolCall {
                id: String::new(),
                name: String::new(),
                arguments: String::new(),
                index: 0,
            });
            if let Some(id) = call["id"].as_str() {
                entry.id = id.to_owned();
            }
            if let Some(name) = call["function"]["name"].as_str() {
                entry.name.push_str(name);
            }
            entry
                .arguments
                .push_str(call["function"]["arguments"].as_str().unwrap_or_default());
        }
    }
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert(
        "content".into(),
        if content.is_empty() { Value::Null } else { json!(content) },
    );
    if !reasoning.is_empty() {
        message.insert("reasoning_content".into(), json!(reasoning));
    }
    let calls: Vec<Value> = calls
        .into_values()
        .filter(|call| !call.name.is_empty())
        .map(|call| {
            let arguments = match call.arguments.trim() {
                "" => "{}".to_owned(),
                arguments => arguments.to_owned(),
            };
            json!({"id": call.id, "type": "function", "function": {"name": call.name, "arguments": arguments}})
        })
        .collect();
    if !calls.is_empty() {
        message.insert("tool_calls".into(), Value::Array(calls));
    }
    Ok(json!({
        "id": first["id"],
        "object": "chat.completion",
        "created": first["created"],
        "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total(),
        },
    }))
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::kiro::test_event;

    fn drain(source: &mut dyn ChunkSource, bytes: &[u8]) -> Vec<Value> {
        let mut chunks = source.push(bytes).unwrap();
        chunks.extend(source.finish());
        chunks
    }

    fn deltas(chunks: &[Value]) -> Vec<Value> {
        chunks.iter().map(|chunk| chunk["choices"][0]["delta"].clone()).collect()
    }

    // go: internal/handlers/chat/kiro_handler_test.go::TestForwardKiroRequest_Success
    #[test]
    fn kiro_eventstream_response_and_finish_reason_are_forwarded() {
        let frame = test_event("assistantResponseEvent", r#"{"content":"kiro response"}"#);
        let mut source = EventSource::new("grok-4");
        let chunks = source.push(&frame).expect("eventstream response");
        let chunks = chunks.into_iter().chain(source.finish()).collect::<Vec<_>>();
        assert!(chunks.iter().any(|chunk| chunk["choices"][0]["delta"]["content"] == "kiro response"));
        assert_eq!(chunks.last().expect("terminal chunk")["choices"][0]["finish_reason"], "stop");
    }

    // go: internal/handlers/chat/kiro_handler_test.go::TestForwardKiroRequest_ReasoningContent
    #[test]
    fn kiro_eventstream_preserves_reasoning_and_final_answer() {
        let mut frames = test_event("reasoningContentEvent", r#"{"text":"thinking step by step"}"#);
        frames.extend(test_event("assistantResponseEvent", r#"{"content":"final answer"}"#));
        let mut source = EventSource::new("grok-4");
        let chunks = source.push(&frames).expect("reasoning and text events");
        assert!(chunks.iter().any(|chunk| chunk["choices"][0]["delta"]["reasoning_content"] == "thinking step by step"));
        assert!(chunks.iter().any(|chunk| chunk["choices"][0]["delta"]["content"] == "final answer"));
    }

    // go: internal/handlers/chat/kiro_handler_test.go::TestForwardKiroRequest_ToolUse
    #[test]
    fn kiro_tool_use_event_emits_complete_tool_call() {
        let frame = test_event(
            "toolUseEvent",
            r#"{"toolUseId":"call_abc123","name":"get_weather","content":"{\"location\":\"Jakarta\"}"}"#,
        );
        let mut source = EventSource::new("grok-4");
        let chunks = source.push(&frame).expect("tool event");
        let chunks = chunks.into_iter().chain(source.finish()).collect::<Vec<_>>();
        assert!(chunks.iter().any(|chunk| chunk.to_string().contains("get_weather")));
        assert_eq!(chunks.last().expect("terminal chunk")["choices"][0]["finish_reason"], "tool_calls");
    }

    // go: internal/handlers/chat/kiro_handler_test.go::TestForwardKiroRequest_ReassemblesFragmentedToolInput
    #[test]
    fn kiro_integrity_gate_reassembles_fragmented_tool_input() {
        let mut bytes = test_event("toolUseEvent", r#"{"name":"get_weather","toolUseId":"tooluse_abc"}"#);
        for fragment in [r#"{"ci"#, r#"ty": "Jak"#, r#"arta", "unit": "celsius"}"#] {
            bytes.extend(test_event(
                "toolUseEvent",
                &json!({"name":"get_weather","toolUseId":"tooluse_abc","input":fragment}).to_string(),
            ));
        }
        let mut source = EventSource::new("auto");
        source.gate_off = false;
        let chunks = source.push(&bytes).expect("eventstream is decoded");
        let chunks = chunks.into_iter().chain(source.finish()).collect::<Vec<_>>();
        let tool = chunks
            .iter()
            .find_map(|chunk| chunk.pointer("/choices/0/delta/tool_calls/0/function/arguments"))
            .expect("completed tool arguments");
        assert_eq!(tool, r#"{"city": "Jakarta", "unit": "celsius"}"#);
        assert_eq!(chunks.last().expect("terminal chunk")["choices"][0]["finish_reason"], "tool_calls");
    }

    // go: internal/proxy/executor/kiro_test.go::TestKiroIntegrityGateToggle
    #[test]
    fn integrity_gate_toggle_reads_off_spellings() {
        for (value, gate_on) in [
            ("", true),
            ("on", true),
            ("off", false),
            (" OFF ", false),
            ("0", false),
            ("false", false),
            ("no", false),
        ] {
            assert_eq!(!gate_off_for(value), gate_on, "KIRO_INTEGRITY_GATE={value:?}");
        }
    }

    // go: internal/proxy/executor/kiro_test.go::TestHandleKiroStream_IntegrityGateOnEmitsCompleteToolCall
    #[test]
    fn gate_on_holds_a_tool_call_until_its_arguments_are_whole() {
        let mut source = EventSource::new("claude-sonnet-4.5");
        source.gate_off = false;
        let mut bytes = test_event("toolUseEvent", r#"{"name":"lookup","toolUseId":"t1","input":"{\"q\":"}"#);
        bytes.extend(test_event("toolUseEvent", r#"{"name":"lookup","toolUseId":"t1","input":"1}"}"#));
        let chunks = drain(&mut source, &bytes);
        let calls: Vec<_> = deltas(&chunks).into_iter().filter(|d| d.get("tool_calls").is_some()).collect();
        assert_eq!(calls.len(), 1, "{chunks:?}");
        assert_eq!(calls[0]["tool_calls"][0]["function"]["arguments"], r#"{"q":1}"#);
        assert_eq!(chunks.last().unwrap()["choices"][0]["finish_reason"], "tool_calls");
    }

    // go: internal/proxy/executor/kiro_test.go::TestHandleKiroStream_IntegrityGateOffStreamsToolFragments
    #[test]
    fn gate_off_streams_each_tool_fragment() {
        let mut source = EventSource::new("claude-sonnet-4.5");
        source.gate_off = true;
        let first = test_event("toolUseEvent", r#"{"name":"lookup","toolUseId":"t1","input":"{\"q\":"}"#);
        let live = source.push(&first).unwrap();
        assert_eq!(live.len(), 1, "the fragment is out before the turn ends");
        let call = &live[0]["choices"][0]["delta"]["tool_calls"][0];
        assert_eq!((call["id"].as_str(), call["function"]["name"].as_str()), (Some("t1"), Some("lookup")));
        assert_eq!(call["function"]["arguments"], r#"{"q":"#, "the first argument fragment is in the stream");
        let rest = source.push(&test_event("toolUseEvent", r#"{"name":"lookup","toolUseId":"t1","input":"1}"}"#)).unwrap();
        assert!(rest[0]["choices"][0]["delta"]["tool_calls"][0].get("id").is_none());
    }

    #[test]
    fn a_frame_split_across_reads_is_decoded_once_complete() {
        let frame = test_event("assistantResponseEvent", r#"{"content":"Hello"}"#);
        let (head, tail) = frame.split_at(frame.len() / 2);
        let mut source = EventSource::new("claude-sonnet-4.5");
        assert!(source.push(head).unwrap().is_empty());
        assert!(source.truncated());
        assert_eq!(source.push(tail).unwrap().len(), 1);
        assert!(!source.truncated());
        assert_eq!(source.usage().completion_tokens, 1);
    }

    fn responses_sse(events: &[&str]) -> Vec<u8> {
        events.iter().map(|event| format!("data: {event}\n\n")).collect::<String>().into_bytes()
    }

    #[test]
    fn create_response_events_become_chat_chunks_with_usage() {
        let mut source = CreateSource::new("claude-sonnet-4.5");
        let chunks = drain(
            &mut source,
            &responses_sse(&[
                r#"{"type":"response.reasoning_text.delta","delta":"think"}"#,
                r#"{"type":"response.output_text.delta","delta":"hello"}"#,
                r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":10,"output_tokens":3}}}"#,
            ]),
        );
        let completion = fold(&chunks, "claude-sonnet-4.5", source.usage()).unwrap();
        assert_eq!(completion["choices"][0]["message"]["content"], "hello");
        assert_eq!(completion["choices"][0]["message"]["reasoning_content"], "think");
        assert_eq!(completion["choices"][0]["finish_reason"], "stop");
        assert_eq!(completion["usage"]["prompt_tokens"], 10);
        assert_eq!(source.usage().completion_tokens, 3);
    }

    #[test]
    fn create_response_tool_calls_and_errors() {
        let mut source = CreateSource::new("m");
        let chunks = drain(
            &mut source,
            &responses_sse(&[
                r#"{"type":"response.output_item.added","item":{"type":"function_call","call_id":"c1","name":"lookup"}}"#,
                r#"{"type":"response.function_call_arguments.delta","delta":"{}"}"#,
                r#"{"type":"response.completed","response":{}}"#,
            ]),
        );
        let completion = fold(&chunks, "m", Usage::default()).unwrap();
        assert_eq!(completion["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(completion["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "lookup");

        let mut failing = CreateSource::new("m");
        let chunks = failing
            .push(&responses_sse(&[r#"{"type":"error","error":{"message":"denied"}}"#, r#"{"type":"response.output_text.delta","delta":"late"}"#]))
            .unwrap();
        assert!(failing.is_done());
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0]["error"]["message"], "denied");
    }
}
