use super::engine::Engine;
use super::schema::ResponseSchema;
use super::sse::{
    decode_payload, next_sse_event, payload_text, rebuild_event, remap, set_payload_text,
    split_event_prefix, sse_payload,
};
use super::types::{Audit, Decision, MaskAllow, Target};
use serde_json::{Map, Value};
use std::io;

/// How much model text the outbound scanner keeps back before deciding on it. A
/// value is routinely split across two deltas, so judging each frame alone would
/// miss every address that landed on a boundary.
pub const SCAN_WINDOW_CHARS: usize = 512;

/// What the client is told when a response is cut by a policy. It names no
/// detector and no matched value: a message that said what was found would
/// confirm to a prober which patterns this install runs.
pub const BLOCKED_MESSAGE: &str = "Response blocked by a configured guardrail policy";

const SSE_DONE_FRAME: &str = "data: [DONE]\n\n";
const SSE_STOP_TERMINAL: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
const CLAUDE_BLOCK_FRAME: &str = "data: {\"type\":\"message_stop\"}\n\n";

fn responses_block_frames() -> String {
    format!(
        "event: response.failed\ndata: {{\"type\":\"response.failed\",\"response\":{{\"id\":\"guardrail\",\"status\":\"failed\",\"error\":{{\"code\":\"guardrail_blocked\",\"message\":\"{BLOCKED_MESSAGE}\"}}}}}}\n\n"
    )
}

/// Wire format of a stream, which decides the frames a block closes it with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamFormat {
    /// Chat Completions: the default for `/v1/chat/completions` and relayed streams.
    #[default]
    OpenAi,
    /// Anthropic Messages event shape.
    Claude,
    /// `/v1/responses` event shape.
    Responses,
}

/// The client side of a filtered response.
pub trait ResponseSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn flush(&mut self) {}
    /// Plain-text error answer, used when a block fires before the status line is spent.
    fn error(&mut self, status: u16, message: &str);
}

/// One complete event held back while its text may still grow. A frame without
/// judged text still queues, so it cannot overtake model frames in the window.
struct PendingFrame {
    prefix: Vec<u8>,
    payload: Option<Map<String, Value>>,
    /// The event exactly as it arrived; a clean frame is relayed from here
    /// because re-encoding would reorder keys.
    raw: Vec<u8>,
    text: String,
}

/// Applies an engine to a streamed response on its way to the client. Each event
/// is decoded, its model text appended to a sliding window, and only frames
/// whose text has settled are re-encoded and released.
pub struct Outbound<S: ResponseSink> {
    sink: S,
    engine: Engine,
    audit: Option<Audit>,
    format: StreamFormat,
    mask_allow: Option<MaskAllow>,
    held: Vec<PendingFrame>,
    frame: Vec<u8>,
    schema: Option<ResponseSchema>,
    acc_text: String,
    blocked: bool,
    terminated: bool,
    committed: bool,
}

impl<S: ResponseSink> Outbound<S> {
    /// Wrap `sink`; `None` when the engine does nothing, so a disabled policy
    /// costs the caller nothing.
    pub fn new_for(
        sink: S,
        engine: Engine,
        audit: Option<Audit>,
        format: StreamFormat,
        allow: Option<MaskAllow>,
    ) -> Option<Self> {
        if !engine.enabled() {
            return None;
        }
        Some(Self {
            sink,
            engine,
            audit,
            format,
            mask_allow: allow,
            held: Vec::new(),
            frame: Vec::new(),
            schema: None,
            acc_text: String::new(),
            blocked: false,
            terminated: false,
            committed: false,
        })
    }

    /// Judge the stream's accumulated text against a `response_format` schema when it ends.
    pub fn with_schema(mut self, schema: Option<ResponseSchema>) -> Self {
        self.schema = schema;
        self
    }

    pub fn sink(&self) -> &S {
        &self.sink
    }

    /// Whether the response was cut short.
    pub fn blocked(&self) -> bool {
        self.blocked
    }

    /// Record that the status line is spent.
    pub fn write_header(&mut self) {
        self.committed = true;
    }

    /// Filter complete SSE events and withhold a partial one.
    pub fn write(&mut self, p: &[u8]) -> io::Result<()> {
        if self.blocked {
            return Ok(()); // swallow: nothing after a block reaches the client
        }
        self.frame.extend_from_slice(p);
        while !self.blocked {
            let Some((event, rest)) = next_sse_event(&self.frame) else {
                break;
            };
            self.frame = rest;
            self.handle_event(event)?;
        }
        Ok(())
    }

    /// Forward a flush. Held text is deliberately not released: that would
    /// defeat the window. [`Outbound::close`] discharges it.
    pub fn flush(&mut self) {
        if !self.blocked {
            self.sink.flush();
        }
    }

    /// Release the held text and terminate a blocked stream, so the last tokens
    /// are not lost and a cut turn does not hang the client.
    pub fn close(&mut self) {
        if !self.blocked {
            // A trailing event with no blank line still belongs to the client.
            if self.frame.iter().any(|b| !b.is_ascii_whitespace()) {
                let mut pending = std::mem::take(&mut self.frame);
                pending.extend_from_slice(b"\n\n");
                if let Some((event, _)) = next_sse_event(&pending)
                    && self.handle_event(event).is_err()
                {
                    return;
                }
            }
            if self.release(true).is_err() {
                return;
            }
            self.check_stream_schema();
        }
        let _ = self.write_terminal_frames();
        self.sink.flush();
    }

    /// Judge the accumulated text once, after the last frame. Audit-only: the
    /// answer is already on the wire.
    fn check_stream_schema(&mut self) {
        let Some(schema) = &self.schema else { return };
        if self.acc_text.is_empty() {
            return;
        }
        let Some(d) = schema.check_stream(&self.acc_text, Some(&self.engine)) else {
            return;
        };
        if let Some(a) = &self.audit {
            a(&d, &Target::default());
        } else if let Some(a) = &schema.audit {
            a(&d, &Target::default());
        }
    }

    fn handle_event(&mut self, event: Vec<u8>) -> io::Result<()> {
        let mut frame = PendingFrame {
            prefix: split_event_prefix(&event),
            payload: None,
            raw: event.clone(),
            text: String::new(),
        };
        // A comment, event name, `[DONE]`, usage-only chunk or provider error
        // frame carries no model text, but still joins the queue.
        if let Some(decoded) = sse_payload(&event).and_then(|p| decode_payload(&p)) {
            frame.text = payload_text(&decoded).concat();
            frame.payload = Some(decoded);
            if self.schema.is_some() {
                self.acc_text.push_str(&frame.text);
            }
        }
        // Judged over the whole window: the value may have started frames ago.
        let mut window = window_text(&self.held);
        window.push_str(&frame.text);
        let decision = self.scan_text(&window);
        if decision.blocked() {
            return self.block(&decision);
        }
        self.held.push(frame);
        self.release(false)
    }

    /// Write the frames whose text can no longer change; keep the rest held.
    fn release(&mut self, final_: bool) -> io::Result<()> {
        if self.held.is_empty() {
            return Ok(());
        }
        let keep = if final_ { 0 } else { tail_frames(&self.held) };
        if keep == self.held.len() {
            return Ok(()); // nothing has settled yet
        }
        let settled: Vec<PendingFrame> = self.held.drain(..self.held.len() - keep).collect();
        self.write_frames(&settled)
    }

    /// Mask and write a window as one piece of text so a value spanning several
    /// frames is redacted once.
    fn write_frames(&mut self, window: &[PendingFrame]) -> io::Result<()> {
        if window.is_empty() {
            return Ok(());
        }
        let original = window_text(window);
        let decision = self.scan_text(&original);
        // Every window that found something is reported, not only one that
        // rewrote a frame: log_only and warn change nothing but still need a trail.
        if !decision.findings.is_empty()
            && let Some(a) = &self.audit
        {
            a(&decision, &Target::default());
        }
        let Some(mutated) = decision.mutated else {
            for f in window {
                self.write_frame(&f.raw)?;
            }
            return Ok(());
        };
        let spans: Vec<usize> = window.iter().map(|f| f.text.len()).collect();
        let parts = remap(&original, &mutated, &spans);
        for (f, part) in window.iter().zip(parts) {
            // A frame the redaction did not touch is relayed untouched.
            if part == f.text {
                self.write_frame(&f.raw)?;
                continue;
            }
            let encoded = encode_payload(f.payload.clone(), part);
            self.write_frame(&rebuild_event(&f.prefix, &encoded))?;
        }
        Ok(())
    }

    /// Cut the stream; whatever is still held belongs to the same verdict.
    fn block(&mut self, decision: &Decision) -> io::Result<()> {
        self.blocked = true;
        self.held.clear();
        self.frame.clear();
        if let Some(a) = &self.audit {
            a(decision, &Target::default());
        }
        // Before the status line is spent the client can still be told why in a
        // real status; after it, the turn is ended inside the stream.
        if !self.committed {
            self.committed = true;
            self.terminated = true;
            self.sink.error(502, &format!("{BLOCKED_MESSAGE}."));
            return Ok(());
        }
        self.write_terminal_frames()
    }

    /// Close a blocked stream in the wire format the client reads; an
    /// unterminated stream reads as a hung request to strict clients.
    fn write_terminal_frames(&mut self) -> io::Result<()> {
        if self.terminated || !self.blocked {
            return Ok(());
        }
        self.terminated = true;
        match self.format {
            StreamFormat::Claude => self.write_frame(CLAUDE_BLOCK_FRAME.as_bytes()),
            StreamFormat::Responses => self.write_frame(responses_block_frames().as_bytes()),
            StreamFormat::OpenAi => {
                self.write_frame(SSE_STOP_TERMINAL.as_bytes())?;
                self.write_frame(SSE_DONE_FRAME.as_bytes())
            }
        }
    }

    fn write_frame(&mut self, event: &[u8]) -> io::Result<()> {
        if event.is_empty() {
            return Ok(());
        }
        self.sink.write(event)?;
        self.sink.flush();
        Ok(())
    }

    fn scan_text(&self, text: &str) -> Decision {
        self.engine.scan_with(text, self.mask_allow.as_ref())
    }
}

fn encode_payload(payload: Option<Map<String, Value>>, text: String) -> Vec<u8> {
    let mut payload = payload.unwrap_or_default();
    set_payload_text(&mut payload, &[text]);
    serde_json::to_vec(&Value::Object(payload)).unwrap_or_else(|_| b"null".to_vec())
}

fn window_text(frames: &[PendingFrame]) -> String {
    frames.iter().map(|f| f.text.as_str()).collect()
}

/// How many held frames cover the last [`SCAN_WINDOW_CHARS`] of text; those may
/// still be part of a value that continues, so they stay held.
fn tail_frames(held: &[PendingFrame]) -> usize {
    let (mut keep, mut budget) = (0, 0);
    for f in held.iter().rev() {
        budget += f.text.len();
        keep += 1;
        if budget >= SCAN_WINDOW_CHARS {
            break;
        }
    }
    keep
}

/// Apply the engine to a non-streamed response body: JSON bodies are walked,
/// anything else is scanned as plain text. Blocked or untouched bodies come back
/// as they arrived.
pub fn scan_response_body(
    engine: &Engine,
    body: &[u8],
    allow: Option<&MaskAllow>,
) -> (Vec<u8>, Decision) {
    if !engine.enabled() || body.is_empty() {
        return (body.to_vec(), Decision::allow());
    }
    let Ok(mut payload) = serde_json::from_slice::<Value>(body) else {
        let text = String::from_utf8_lossy(body);
        let decision = engine.scan_with(&text, allow);
        if decision.blocked() {
            return (body.to_vec(), decision);
        }
        return match decision.mutated.clone() {
            Some(m) => (m.into_bytes(), decision),
            None => (body.to_vec(), decision),
        };
    };
    let decision = engine.scan_json_allow(&mut payload, allow);
    if !decision.was_mutated() {
        return (body.to_vec(), decision);
    }
    match serde_json::to_vec(&payload) {
        Ok(out) => (out, decision),
        Err(_) => (body.to_vec(), decision),
    }
}
