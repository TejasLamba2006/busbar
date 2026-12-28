//! Byte-level terminal-frame detection and stream-abort framing (Go `sse_terminal.go`,
//! `sse_error.go`). Scanners work on raw bytes so a token split across reads can be found
//! again through the caller's rolling window.


use bytes::Bytes;
use serde_json::Value;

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
/// thinking, or tool calls, in the Chat, Messages or Responses wire. Role-only deltas, empty
/// reasoning and empty finish frames do not count. One write can hold several events, so each
/// line is judged on its own. Takes whole lines: a `data:` payload cut in two is not JSON.
pub fn has_sse_content(chunk: &[u8]) -> bool {
    chunk.split(|byte| *byte == b'\n').any(|line| {
        let line = line.trim_ascii();
        let payload = line.strip_prefix(b"data:").unwrap_or(line).trim_ascii_start();
        payload.starts_with(b"{")
            && serde_json::from_slice::<Value>(payload).is_ok_and(|event| event_has_content(&event))
    })
}

fn event_has_content(event: &Value) -> bool {
    let filled = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).is_some_and(|text| !text.is_empty());
    match event.get("type").and_then(Value::as_str).unwrap_or_default() {
        "content_block_delta" => event.get("delta").is_some_and(|delta| {
            filled(delta, "text") || filled(delta, "thinking") || delta["type"] == "signature_delta"
        }),
        "content_block_start" => matches!(
            event["content_block"]["type"].as_str(),
            Some("tool_use" | "thinking" | "redacted_thinking")
        ),
        "redacted_thinking" | "response.output_text.delta" | "response.output_item.added" => true,
        "response.reasoning_text.delta" | "response.reasoning_summary_text.delta" => filled(event, "delta"),
        "response.reasoning_summary_text.done" => filled(event, "text"),
        _ => {
            let choices = event.get("choices").and_then(Value::as_array).into_iter().flatten();
            choices
                .flat_map(|choice| [choice.get("delta"), choice.get("message")])
                .chain([event.get("message")])
                .flatten()
                .any(|part| {
                    ["content", "reasoning_content", "reasoning"].iter().any(|key| filled(part, key))
                        || part.get("tool_calls").and_then(Value::as_array).is_some_and(|calls| !calls.is_empty())
                })
        }
    }
}

/// Whether a complete JSON data payload contains a nonempty tool-call array.
pub(crate) fn carries_tool_call(payload: &[u8]) -> bool {
    serde_json::from_slice::<Value>(payload)
        .ok()
        .and_then(|event| event.get("choices").cloned())
        .and_then(|choices| choices.as_array().cloned())
        .is_some_and(|choices| {
            choices.iter().any(|choice| {
                ["delta", "message"].iter().any(|key| {
                    choice
                        .get(*key)
                        .and_then(|part| part.get("tool_calls"))
                        .and_then(Value::as_array)
                        .is_some_and(|calls| !calls.is_empty())
                })
            })
        })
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
    fn content_is_found_in_spaced_json_and_not_in_a_role_only_turn() {
        for spaced in [
            r#"data: {"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c"}]}}]}"#,
            r#"data: {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "hi"}}"#,
            r#"data: {"choices": [{"delta": {"content": "hi"}}]}"#,
        ] {
            assert!(has_sse_content(spaced.as_bytes()), "{spaced}");
        }
        let role_only = br#"data: {"choices": [{"delta": {"role": "assistant", "content": ""}, "finish_reason": null}]}"#;
        assert!(!has_sse_content(role_only));
    }

    #[test]
    fn done_sentinel_is_a_whole_line() {
        assert!(payload_is_done(b"data: [DONE]\n"));
        assert!(payload_is_done(b"[DONE]\r\n"));
        assert!(!payload_is_done(b"data: {\"content\":\"[DONE]\"}\n"));
    }
}
