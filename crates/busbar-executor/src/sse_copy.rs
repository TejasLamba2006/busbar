//! Raw OpenAI SSE passthrough that keeps a stream compliant for strict clients (Go
//! `sse_copy.go`). Bytes are relayed line by line with only a short unterminated fragment
//! held back, so the first content byte is never delayed. Along the way:
//!
//! * a bare `data: [DONE]` with no prior terminal frame gains a `finish_reason: "stop"`
//!   (or `"tool_calls"`) frame first, otherwise OpenAI clients fail with "stream closed
//!   before a finish_reason was received";
//! * EOF before a finish reason or `[DONE]` closes with an error frame and fails the turn;
//! * a read error closes the stream with an in-band error frame, never a fabricated
//!   `finish_reason`;
//! * a provider-injected error event (OpenRouter relaying a dead downstream as
//!   `choices: []` plus `error`) is swallowed and fails the turn.

use busbar_core::Error;
use serde_json::Value;

use crate::{
    sse_error::{SSE_DONE_FRAME, StreamErrorFormat, build_stream_error},
    sse_inband::{
        detect_inband_error, inband_billing_quota_code, is_event_error_line, upstream_failure,
    },
    sse_terminal::{
        carries_tool_call, classify_stream_abort, has_sse_content, has_terminal_token,
        payload_is_done,
    },
    sse_toolcall::ToolCallIdFill,
};

pub const STOP_TERMINAL: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
pub const TOOL_CALLS_TERMINAL: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n";
/// A stream that closed mid-turn: no finish reason, no `[DONE]`.
pub(crate) const CUT_STREAM_MESSAGE: &str = "upstream stream ended before it finished";

/// Cap on the unterminated line fragment held back between reads. A real sentinel line is a few
/// dozen bytes, so anything longer is mid-line content streaming through.
const MAX_HOLDBACK: usize = 4096;
/// Rolling window that catches a terminal token split across two reads.
const TAIL_SIZE: usize = 64;

/// Rewrites a `data:` payload needing repair (e.g. the reasoning-alias lift).
pub type Patcher = Box<dyn Fn(&[u8]) -> Vec<u8> + Send + Sync>;

/// Why a relayed turn is reported as failed.
#[derive(Debug)]
pub enum SseCopyError {
    /// A provider-injected error event with no completion; carries the failure the fallback
    /// layer acts on.
    Upstream(Error),
    /// A structured billing-quota frame before any output: credential-scoped and reversible,
    /// so the combo rotates the account (issue #1774).
    PreOutputQuota { code: &'static str, message: String },
    /// A billing-quota frame after output was relayed: the turn is final and the chain stops.
    InbandFinish { message: String },
    /// The upstream read failed after the 200 was committed.
    Read(String),
}

impl SseCopyError {
    pub fn into_error(self) -> Error {
        match self {
            Self::Upstream(error) => error,
            Self::PreOutputQuota { code, message } => Error::Upstream {
                status: 429,
                body: format!(
                    "streaming upstream carried a pre-output billing-quota error ({code}): {message}"
                ),
            },
            Self::InbandFinish { message } => Error::Upstream {
                status: 502,
                body: format!("streaming upstream carried an in-band error: {message}"),
            },
            Self::Read(cause) => Error::Transport(format!("read upstream stream: {cause}")),
        }
    }
}

/// Some servers close a tool-calling turn with `stop`, which ends an agent's loop before the
/// tool runs.
fn stop_after_tool_calls(payload: &[u8]) -> Option<Vec<u8>> {
    // Only a finish frame names `stop` as a string; skip parsing every other delta.
    if !payload.windows(6).any(|window| window == b"\"stop\"") {
        return None;
    }
    let mut frame: Value = serde_json::from_slice(payload).ok()?;
    let mut changed = false;
    for choice in frame.get_mut("choices")?.as_array_mut()? {
        if choice.get("finish_reason").is_some_and(|reason| reason == "stop") {
            choice["finish_reason"] = "tool_calls".into();
            changed = true;
        }
    }
    if changed { serde_json::to_vec(&frame).ok() } else { None }
}

pub struct SseCopier {
    out: Vec<u8>,
    format: StreamErrorFormat,
    /// Unterminated trailing line fragment.
    pending: Vec<u8>,
    tail: Vec<u8>,
    /// Trailing `\n` count of everything written, capped at 2.
    trailing_nl: u8,
    has_terminal: bool,
    has_done: bool,
    seen_sse: bool,
    /// A relayed delta carried a non-empty `tool_calls`, so the injected terminal reports it.
    saw_tool_call: bool,
    tool_fill: ToolCallIdFill,
    patchers: Vec<Patcher>,
    /// First provider-injected error event swallowed from the relay.
    inband: Option<(u16, String)>,
    /// Client-visible content was relayed, which makes a later billing-quota frame final.
    relayed_output: bool,
    pre_output_quota: Option<&'static str>,
    committed_quota: bool,
}

impl SseCopier {
    pub fn new(format: StreamErrorFormat, patchers: Vec<Patcher>) -> Self {
        Self {
            out: Vec::new(),
            format,
            pending: Vec::new(),
            tail: Vec::with_capacity(TAIL_SIZE),
            trailing_nl: 2,
            has_terminal: false,
            has_done: false,
            seen_sse: false,
            saw_tool_call: false,
            tool_fill: ToolCallIdFill::new(),
            patchers,
            inband: None,
            relayed_output: false,
            pre_output_quota: None,
            committed_quota: false,
        }
    }

    /// Bytes for the client produced since the last call.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    pub fn is_done(&self) -> bool {
        self.has_done
    }

    /// Observe one raw read, forward complete lines, hold back the unterminated fragment.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<(), SseCopyError> {
        if chunk.windows(5).any(|window| window == b"data:") {
            self.seen_sse = true;
        }
        self.observe(chunk);
        let data = if self.pending.is_empty() {
            chunk.to_vec()
        } else {
            let mut combined = std::mem::take(&mut self.pending);
            combined.extend_from_slice(chunk);
            combined
        };
        if let Some(last) = data.iter().rposition(|byte| *byte == b'\n') {
            self.write_events(&data[..=last])?;
            if self.has_done {
                return Ok(());
            }
            self.hold(&data[last + 1..]);
        } else {
            self.hold(&data);
        }
        Ok(())
    }

    fn hold(&mut self, fragment: &[u8]) {
        if fragment.is_empty() {
            return;
        }
        let mut fragment = fragment;
        if fragment.len() > MAX_HOLDBACK {
            let (head, tail) = fragment.split_at(fragment.len() - MAX_HOLDBACK);
            self.write_raw(head);
            fragment = tail;
        }
        self.pending.extend_from_slice(fragment);
    }

    /// Forward lines that all end with `\n`. The first real `[DONE]` sentinel line ends the
    /// stream (a terminal frame is injected first when none preceded it); bytes after it are
    /// dropped. Provider-injected error lines are swallowed, not relayed.
    fn write_events(&mut self, complete: &[u8]) -> Result<(), SseCopyError> {
        let (mut start, mut segment) = (0, 0);
        while start < complete.len() {
            let eol = complete[start..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(complete.len() - 1, |at| start + at);
            let line = &complete[start..=eol];
            if payload_is_done(line) {
                self.write_raw(&complete[segment..start]);
                return self.write_done_line();
            }
            if let Some(payload) = line
                .trim_ascii_start()
                .strip_prefix(b"data:")
                .map(<[u8]>::trim_ascii)
                && carries_tool_call(payload)
            {
                self.saw_tool_call = true;
            }
            if self.swallow_inband_error(line) {
                self.write_raw(&complete[segment..start]);
                segment = eol + 1;
                start = eol + 1;
                continue;
            }
            if !self.relayed_output && has_sse_content(line) {
                self.relayed_output = true;
            }
            if let Some(patched) = self.patch_line(line) {
                self.write_raw(&complete[segment..start]);
                self.write_raw(&patched);
                segment = eol + 1;
            }
            start = eol + 1;
        }
        self.write_raw(&complete[segment..]);
        Ok(())
    }

    /// Repairs one complete data line: the configured patchers first, then the tool-call id
    /// fill. Returns the rebuilt line when anything changed.
    fn patch_line(&mut self, line: &[u8]) -> Option<Vec<u8>> {
        let trimmed = line.trim_ascii_start();
        let payload = trimmed.strip_prefix(b"data:")?.trim_ascii();
        if payload.is_empty() || payload == b"[DONE]" {
            return None;
        }
        let mut payload = payload.to_vec();
        let mut changed = false;
        for patch in &self.patchers {
            let next = patch(&payload);
            if next != payload {
                payload = next;
                changed = true;
            }
        }
        if let Some(filled) = self.tool_fill.fill(&payload) {
            payload = filled;
            changed = true;
        }
        if self.saw_tool_call
            && let Some(fixed) = stop_after_tool_calls(&payload)
        {
            payload = fixed;
            changed = true;
        }
        if !changed {
            return None;
        }
        let terminator: &[u8] = if line.ends_with(b"\r\n") {
            b"\r\n"
        } else {
            b"\n"
        };
        let mut out = Vec::with_capacity(payload.len() + 8);
        out.extend_from_slice(b"data: ");
        out.extend_from_slice(&payload);
        out.extend_from_slice(terminator);
        Some(out)
    }

    /// Closes the stream on the `[DONE]` sentinel. An error-only stream closes with the
    /// gateway's own error frame instead of a fabricated successful terminal. Exactly one
    /// sentinel reaches the client: upstream sentinels arrive as `\r\n`, unterminated, or
    /// without the space, and `has_done` makes `finish` skip the tail (#5592).
    fn write_done_line(&mut self) -> Result<(), SseCopyError> {
        if self.inband.is_some() && !self.has_terminal {
            if let Some(code) = self.pre_output_quota {
                // The swallowed billing-quota frame closes the stream with nothing: no gateway
                // error frame may stand in for it.
                self.has_done = true;
                return Err(SseCopyError::PreOutputQuota {
                    code,
                    message: self.inband_message(),
                });
            }
            return self.write_error_close();
        }
        // The sentinel must be its own SSE event: back-to-back terminal chunk and `[DONE]`
        // would join into one payload and fail with "Extra data".
        self.ensure_blank();
        if !self.has_terminal {
            let terminal = if self.saw_tool_call {
                TOOL_CALLS_TERMINAL
            } else {
                STOP_TERMINAL
            };
            self.write_raw(terminal.as_bytes());
            self.has_terminal = true;
        }
        self.write_raw(SSE_DONE_FRAME.as_bytes());
        self.has_done = true;
        Ok(())
    }

    fn inband_message(&self) -> String {
        self.inband
            .as_ref()
            .map(|(_, message)| message.clone())
            .unwrap_or_default()
    }

    /// Whether `line` is a provider-injected error event that must not reach the client,
    /// recording the first one seen. After a terminal frame the answer stands and the error
    /// is left alone.
    fn swallow_inband_error(&mut self, line: &[u8]) -> bool {
        if self.has_terminal {
            return false;
        }
        if is_event_error_line(line) {
            return true;
        }
        let Some((code, message)) = detect_inband_error(line) else {
            return false;
        };
        // A billing-quota frame splits on reversibility: before any output it is
        // credential-scoped and the account can be swapped; after output the turn is final.
        if let Some(quota) = inband_billing_quota_code(line) {
            if self.relayed_output {
                self.committed_quota = true;
            } else {
                self.pre_output_quota = Some(quota);
            }
        }
        self.inband.get_or_insert((code, message));
        true
    }

    /// Converts a recorded provider error into the turn failure, only when the stream carried
    /// no completion.
    pub fn inband_failure(&self) -> Result<(), SseCopyError> {
        match &self.inband {
            Some((code, message)) if !self.has_terminal => {
                Err(SseCopyError::Upstream(upstream_failure(*code, message)))
            }
            _ => Ok(()),
        }
    }

    /// Ends an error-only turn with the gateway's own error frame (which already carries the
    /// closing `[DONE]`); OpenAI clients raise on it rather than keeping truncated text.
    fn write_error_close(&mut self) -> Result<(), SseCopyError> {
        self.ensure_blank();
        let (code, message) = self.inband.clone().unwrap_or((502, String::new()));
        let frame = build_stream_error(code, &message, self.format);
        self.write_raw(&frame);
        // Built before the flags below, which would disarm `inband_failure`.
        let failure = self
            .inband_failure()
            .expect_err("an in-band error was recorded");
        self.has_terminal = true;
        self.has_done = true;
        Err(if self.committed_quota {
            // Committed output plus a billing-quota frame is final: the frame above was
            // relayed, so the chain does not retry the stream on the next account.
            SseCopyError::InbandFinish { message }
        } else {
            failure
        })
    }

    /// Flush the held fragment and close an unterminated stream: blank-line separation, then
    /// `[DONE]`, or an error when no terminal frame was seen. A held `data: [DONE]`
    /// without trailing newline is a deliberate end and gains `stop` instead.
    pub fn finish(&mut self) -> Result<(), SseCopyError> {
        if self.has_done {
            return Ok(());
        }
        if !self.pending.is_empty() {
            let fragment = std::mem::take(&mut self.pending);
            if payload_is_done(&fragment) {
                return self.write_done_line();
            }
            if !self.swallow_inband_error(&fragment) {
                self.write_raw(&fragment);
            }
        }
        if self.seen_sse {
            if self.inband.is_some() && !self.has_terminal {
                if let Some(code) = self.pre_output_quota {
                    self.has_done = true;
                    return Err(SseCopyError::PreOutputQuota {
                        code,
                        message: self.inband_message(),
                    });
                }
                return self.write_error_close();
            }
            self.ensure_blank();
            if !self.has_terminal {
                let frame = build_stream_error(502, CUT_STREAM_MESSAGE, self.format);
                self.write_raw(&frame);
                self.has_done = true;
                return Err(SseCopyError::Upstream(upstream_failure(502, CUT_STREAM_MESSAGE)));
            }
            self.write_raw(SSE_DONE_FRAME.as_bytes());
            self.has_done = true;
        }
        self.inband_failure()
    }

    /// Closes a stream that died after HTTP 200 with an in-band error frame. A fabricated
    /// `stop` or `network_error` finish_reason is worse than nothing: clients read both as a
    /// normal completion and keep the truncated text (upstream decolua/9router 93001213).
    pub fn abort(&mut self, cause: &str) {
        if !self.pending.is_empty() {
            let fragment = std::mem::take(&mut self.pending);
            self.write_raw(&fragment);
        }
        if !self.seen_sse || self.has_done {
            return;
        }
        let (code, message) = classify_stream_abort(cause);
        self.ensure_blank();
        let frame = build_stream_error(code, message, self.format);
        self.write_raw(&frame);
        self.has_terminal = true;
        self.has_done = true;
    }

    /// Records terminal tokens from raw bytes, including tokens split across two reads via
    /// the rolling tail window.
    fn observe(&mut self, chunk: &[u8]) {
        if !self.has_terminal {
            if has_terminal_token(chunk) {
                self.has_terminal = true;
            } else if !self.tail.is_empty() {
                let mut window = self.tail.clone();
                window.extend_from_slice(&chunk[..chunk.len().min(32)]);
                if has_terminal_token(&window) {
                    self.has_terminal = true;
                }
            }
        }
        self.tail.extend_from_slice(chunk);
        if self.tail.len() > TAIL_SIZE {
            self.tail.drain(..self.tail.len() - TAIL_SIZE);
        }
    }

    fn write_raw(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.out.extend_from_slice(bytes);
        let trailing = bytes
            .iter()
            .rev()
            .take(2)
            .take_while(|byte| **byte == b'\n')
            .count();
        self.trailing_nl = if trailing == bytes.len() {
            (usize::from(self.trailing_nl) + trailing).min(2) as u8
        } else {
            trailing as u8
        };
    }

    /// Emits the newlines needed so the next frame starts a fresh SSE event.
    fn ensure_blank(&mut self) {
        match self.trailing_nl {
            0 => self.write_raw(b"\n\n"),
            1 => self.write_raw(b"\n"),
            _ => {}
        }
    }

    /// Drives the copier over a finite sequence of reads, as the Go loop does: stop once the
    /// stream is closed, finish on EOF, abort on a read error.
    #[cfg(test)]
    pub fn run<I>(&mut self, reads: I) -> Result<(), SseCopyError>
    where
        I: IntoIterator<Item = Result<Vec<u8>, String>>,
    {
        for read in reads {
            match read {
                Ok(chunk) if chunk.is_empty() => {}
                Ok(chunk) => {
                    self.feed(&chunk)?;
                    if self.has_done {
                        return self.inband_failure();
                    }
                }
                Err(cause) => {
                    self.abort(&cause);
                    return Err(SseCopyError::Read(cause));
                }
            }
        }
        self.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_call_key_split_between_reads_still_changes_stop_terminal() {
        let mut copier = SseCopier::new(StreamErrorFormat::OpenAi, Vec::new());
        copier
            .feed(br#"data: {"choices":[{"delta":{"tool_calls""#)
            .unwrap();
        copier
            .feed(br#": [{"index":0,"id":"call_1","function":{"name":"lookup","arguments":"{}"}}]}}]}

"#)
            .unwrap();
        copier
            .feed(b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
            .unwrap();
        let output = String::from_utf8(copier.take_output()).unwrap();
        assert!(output.contains(r#""finish_reason":"tool_calls""#), "{output}");
        assert!(!output.contains(r#""finish_reason":"stop""#), "{output}");
    }
}
