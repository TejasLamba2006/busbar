//! Zed's completion stream is JSON Lines, not Server-Sent Events (Go `zed_stream.go`): one JSON
//! object per line, no `data:` prefix, no blank-line terminator. The framer rewrites it into the
//! SSE the shared bridges read, incrementally, so the first line reaches the client without
//! waiting for the second.

use busbar_core::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

/// Tool calls and multimodal payloads run large.
const MAX_LINE_BYTES: usize = 10 * 1024 * 1024;

/// Text of the chat chunk a `failed` status becomes; consumers match on the prefix.
pub(super) const ERROR_PREFIX: &str = "[Zed error] ";

#[derive(Default)]
pub(super) struct JsonlFramer {
    pending: Vec<u8>,
}

impl JsonlFramer {
    /// SSE frames for every line `chunk` completes; a trailing partial line waits for more bytes.
    pub(super) fn push(&mut self, chunk: &[u8]) -> Result<Vec<u8>> {
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut start = 0;
        while let Some(offset) = self.pending[start..].iter().position(|byte| *byte == b'\n') {
            let end = start + offset;
            frame_line(&self.pending[start..end], &mut out);
            start = end + 1;
        }
        self.pending.drain(..start);
        if self.pending.len() > MAX_LINE_BYTES {
            return Err(Error::Transport("zed: stream line exceeds 10 MiB".into()));
        }
        Ok(out)
    }

    /// The frame for a final line that had no trailing newline.
    pub(super) fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        frame_line(&self.pending, &mut out);
        self.pending.clear();
        out
    }
}

/// Re-frames a complete JSON Lines body as SSE (Go `readAllFramed`). A body the framer refuses is
/// returned as it came, leaving the caller on its own error path.
pub(super) fn read_all_framed(body: &[u8]) -> Vec<u8> {
    let mut framer = JsonlFramer::default();
    match framer.push(body) {
        Ok(mut out) => {
            out.extend(framer.finish());
            out
        }
        Err(_) => body.to_vec(),
    }
}

fn frame_line(line: &[u8], out: &mut Vec<u8>) {
    let line = line.trim_ascii();
    if line.is_empty() {
        return;
    }
    if line.starts_with(b"data:") || line.starts_with(b"event:") {
        // Already SSE framing: adding `data: ` again would produce `data: data: {...}`.
        out.extend_from_slice(line);
        out.extend_from_slice(b"\n\n");
        return;
    }
    if line[0] != b'{' && line[0] != b'[' {
        return;
    }
    let payload = if line == b"[DONE]" {
        Some(b"[DONE]".to_vec())
    } else {
        unwrap_line(line)
    };
    if let Some(payload) = payload {
        out.extend_from_slice(b"data: ");
        out.extend_from_slice(&payload);
        out.extend_from_slice(b"\n\n");
    }
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    event: Option<&'a RawValue>,
    #[serde(borrow)]
    status: Option<&'a RawValue>,
}

/// The JSON payload to forward for one upstream line (Go `zedUnwrapLine`). Lines that are neither
/// an event nor a status pass through; a `failed` status becomes an OpenAI chat chunk carrying
/// the error text; a `stream_ended` status becomes `[DONE]`; any other status is dropped.
pub(super) fn unwrap_line(line: &[u8]) -> Option<Vec<u8>> {
    let envelope = if line.first() == Some(&b'{') {
        serde_json::from_slice::<Envelope>(line).ok()
    } else {
        None
    };
    let Some(envelope) = envelope else {
        return Some(line.to_vec());
    };
    if let Some(event) = envelope.event {
        return Some(event.get().trim().as_bytes().to_vec());
    }
    let Some(status) = envelope.status else {
        return Some(line.to_vec());
    };
    match serde_json::from_str::<Value>(status.get()) {
        // Upstream normalizeStatus accepts a bare string as {type: string}.
        Ok(Value::String(kind)) => match kind.as_str() {
            "stream_ended" => Some(b"[DONE]".to_vec()),
            "failed" => Some(error_chunk("request failed")),
            _ => None,
        },
        Ok(Value::Object(status)) => status_frame(status),
        _ => None,
    }
}

fn status_frame(status: serde_json::Map<String, Value>) -> Option<Vec<u8>> {
    let (kind, status) = match status.get("type").and_then(Value::as_str) {
        Some(kind) => (kind.to_owned(), status),
        None => {
            let nested = status
                .iter()
                .find_map(|(key, value)| Some((key.clone(), value.as_object()?.clone())));
            nested.unwrap_or_default()
        }
    };
    let flag = |key: &str| match status.get(key) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => text == "true",
        _ => false,
    };
    if kind == "failed" || flag("failed") {
        let message = ["message", "error", "code"]
            .iter()
            .find_map(|key| status.get(*key)?.as_str().filter(|text| !text.is_empty()))
            .unwrap_or("request failed");
        return Some(error_chunk(message));
    }
    if kind == "stream_ended" || flag("stream_ended") {
        return Some(b"[DONE]".to_vec());
    }
    None
}

fn error_chunk(message: &str) -> Vec<u8> {
    let chunk = json!({
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": {"content": format!("{ERROR_PREFIX}{message}")},
            "finish_reason": "stop",
        }],
    });
    serde_json::to_vec(&chunk).unwrap_or_default()
}

/// The error text of a chunk [`error_chunk`] made, `None` for any other event payload.
pub(super) fn error_chunk_message(data: &str) -> Option<String> {
    if !data.contains(ERROR_PREFIX) {
        return None;
    }
    let chunk: Value = serde_json::from_str(data).ok()?;
    let content = chunk.pointer("/choices/0/delta/content")?.as_str()?;
    Some(content.strip_prefix(ERROR_PREFIX)?.to_owned())
}

/// Whether a body is a JSON Lines stream rather than an SSE one: it starts with a JSON value, not
/// with `data:` or `event:`.
pub(super) fn looks_like_jsonl(body: &[u8]) -> bool {
    let trimmed = body.trim_ascii_start();
    if trimmed.starts_with(b"data:") || trimmed.starts_with(b"event:") {
        return false;
    }
    matches!(trimmed.first(), Some(b'{' | b'['))
}
