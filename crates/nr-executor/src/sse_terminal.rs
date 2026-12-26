//! Byte-level terminal-frame detection and stream-abort framing (Go `sse_terminal.go`,
//! `sse_error.go`). Scanners work on raw bytes so a token split across reads can be found
//! again through the caller's rolling window.


use bytes::Bytes;

use crate::sse_error::{StreamErrorFormat, build_stream_error};

pub type ClientStreamFormat = StreamErrorFormat;

/// Status and message the client sees for a mid-stream read failure. A stall watchdog and a
/// dying socket are different failures and the client can tell them apart.
pub(crate) fn classify_stream_abort(cause: &str) -> (u16, &'static str) {
    if cause.contains("stream stall timeout") {
        (504, "stream stall timeout")
    } else if cause.contains("cancelled") || cause.contains("canceled") {
        (499, "upstream request aborted")
    } else {
        (502, "upstream connection lost")
    }
}

pub fn abort_frame(cause: &str, format: ClientStreamFormat) -> Bytes {
    let (code, message) = classify_stream_abort(cause);
    build_stream_error(code, message, format)
}

/// Whether a single SSE line is the `[DONE]` sentinel: a bare `[DONE]` line or a `data:` line
/// whose payload is `[DONE]`. A substring inside JSON content is not a sentinel.
pub(crate) fn payload_is_done(line: &[u8]) -> bool {
    let trimmed = line.trim_ascii();
    trimmed == b"[DONE]"
        || trimmed
            .strip_prefix(b"data:")
            .is_some_and(|payload| payload.trim_ascii() == b"[DONE]")
}

/// Go `NormalizeEmptyFinishReason`: rewrites an empty-string `finish_reason` / `stop_reason` to
/// `null` in one relayed data payload (CodeBuddy), so the client never sees the out-of-schema
/// `""` and the terminal injector stays armed. Operates on the raw bytes: spacing and key order
/// of the frame are left alone.
pub(crate) fn normalize_empty_finish_reason(payload: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let mut out = std::borrow::Cow::Borrowed(payload);
    for key in ["\"finish_reason\"", "\"stop_reason\""] {
        let mut from = 0;
        while let Some(at) = find(&out[from..], key.as_bytes()) {
            let mut value = from + at + key.len();
            if out.get(value) != Some(&b':') {
                from = value;
                continue;
            }
            value += 1;
            while matches!(out.get(value), Some(b' ' | b'\t')) {
                value += 1;
            }
            if out.get(value..value + 2) == Some(&b"\"\""[..]) {
                drop(out.to_mut().splice(value..value + 2, *b"null"));
                from = value + 4;
            } else {
                from = value;
            }
        }
    }
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Whether the bytes carry a non-null, non-empty terminal token: a real `finish_reason`, a
/// Claude `stop_reason`, `message_stop` or a Responses turn-end event. Null and `""` do not
/// count (CodeBuddy pads every per-choice frame with `"finish_reason": ""`).
pub(crate) fn has_terminal_token(bytes: &[u8]) -> bool {
    contains(bytes, b"\"message_stop\"")
        || has_responses_terminal(bytes)
        || has_terminal_value(bytes, b"\"stop_reason\"")
        || has_terminal_value(bytes, b"\"finish_reason\"")
}

/// Whether `key:` appears with a value that is neither null nor the empty string.
fn has_terminal_value(mut bytes: &[u8], key: &[u8]) -> bool {
    let needle = [key, b":"].concat();
    while let Some(at) = find(bytes, &needle) {
        let mut rest = &bytes[at + needle.len()..];
        while let [b' ' | b'\t', tail @ ..] = rest {
            rest = tail;
        }
        // A value split across a read boundary reads as not-a-terminal here; the caller's
        // joined tail window resolves it.
        if rest.len() >= 2 && rest[0] != b'n' && rest[1] != b'"' {
            return true;
        }
        bytes = rest;
    }
    false
}

/// A Responses API turn-end event (#1073).
fn has_responses_terminal(bytes: &[u8]) -> bool {
    [
        &b"\"type\":\"response.completed\""[..],
        b"\"type\":\"response.done\"",
        b"\"type\":\"response.incomplete\"",
    ]
    .iter()
    .any(|needle| contains(bytes, needle))
}

/// Whether an SSE chunk carries client-visible assistant content: visible text, reasoning or
/// thinking, or tool calls. Role-only deltas, empty reasoning and empty finish frames do not
/// count. One write can hold several events, so each line is judged on its own (an empty
/// `content_block_start` must not mask a later non-empty text delta).
pub(crate) fn has_sse_content(chunk: &[u8]) -> bool {
    String::from_utf8_lossy(chunk)
        .split('\n')
        .any(has_sse_content_line)
}

fn has_sse_content_line(line: &str) -> bool {
    let has = |needle: &str| line.contains(needle);
    let non_empty = |key: &str| {
        has(&format!("\"{key}\":\""))
            && !has(&format!("\"{key}\":\"\""))
            && !has(&format!("\"{key}\":null"))
    };
    // OpenAI chat completions
    if non_empty("content") || non_empty("reasoning_content") || non_empty("reasoning") {
        return true;
    }
    if has("\"tool_calls\":[") && !has("\"tool_calls\":[]") {
        return true;
    }
    // Anthropic Messages
    if has("\"type\":\"content_block_delta\"") {
        if has("\"text\":\"") && !has("\"text\":\"\"") {
            return true;
        }
        if non_empty("thinking") || has("\"signature_delta\"") {
            return true;
        }
    }
    if has("\"type\":\"content_block_start\"")
        && (has("\"type\":\"tool_use\"")
            || has("\"type\":\"thinking\"")
            || has("\"type\":\"redacted_thinking\""))
    {
        return true;
    }
    if has("\"redacted_thinking\"") {
        return true;
    }
    // Responses API
    if has("\"response.output_text.delta\"") || has("\"response.output_item.added\"") {
        return true;
    }
    (has("\"response.reasoning_text.delta\"")
        || has("\"response.reasoning_summary_text.delta\"")
        || has("\"response.reasoning_summary_text.done\""))
        && !has("\"delta\":\"\"")
        && !has("\"text\":\"\"")
}

/// A delta with a non-empty `tool_calls` array. The needle spans the key and its bracket so
/// escaped content quoting the field back cannot match.
pub(crate) fn carries_tool_call(mut bytes: &[u8]) -> bool {
    const NEEDLE: &[u8] = b"\"tool_calls\":[";
    while let Some(at) = find(bytes, NEEDLE) {
        let mut open = at + NEEDLE.len();
        while bytes
            .get(open)
            .is_some_and(|byte| matches!(byte, b' ' | b'\t'))
        {
            open += 1;
        }
        if bytes.get(open).is_some_and(|byte| *byte != b']') {
            return true;
        }
        bytes = &bytes[at + NEEDLE.len()..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stall_abort_maps_to_gateway_timeout_frame() {
        let frame = abort_frame("stream stall timeout", ClientStreamFormat::OpenAi);
        assert!(frame.windows(15).any(|window| window == b"gateway_timeout"));
        assert!(
            frame
                .windows(20)
                .any(|window| window == b"stream stall timeout")
        );
    }

    #[test]
    fn done_sentinel_is_a_whole_line() {
        assert!(payload_is_done(b"data: [DONE]\n"));
        assert!(payload_is_done(b"[DONE]\r\n"));
        assert!(!payload_is_done(b"data: {\"content\":\"[DONE]\"}\n"));
    }
}
