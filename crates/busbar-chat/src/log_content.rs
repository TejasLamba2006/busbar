//! What a stored request-detail row keeps of a message (Go `usage_detail.go`): a bounded preview
//! of every content shape, and `name#hash8` signatures for tool calls instead of their arguments.

use serde_json::Value;

use crate::attempt_recorder::truncate_detail_text;
use crate::lanes::guardrails::collapse_oversized_data_url_for_log;
use crate::usage_log::{LoggedMessage, MAX_LOGGED_MESSAGES, MAX_MESSAGE_CONTENT_LEN};

/// FNV-1a 32 of the trimmed arguments, rendered `name#hash8` (Go `toolCallSignature`): the name
/// says what ran, the hash whether two calls were identical, and the (possibly large or secret)
/// arguments are not stored.
pub fn tool_call_signature(name: &str, arguments: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in arguments.trim().bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{name}#{hash:08x}")
}

/// A block's own type, else the key that carries its payload for clients that omit it.
fn block_type(block: &serde_json::Map<String, Value>) -> &str {
    if let Some(kind) = block
        .get("type")
        .and_then(Value::as_str)
        .filter(|kind| !kind.is_empty())
    {
        return kind;
    }
    let present = |key: &str| block.get(key).is_some_and(|value| !value.is_null());
    if present("input") {
        "tool_use"
    } else if present("tool_use_id") {
        "tool_result"
    } else if present("thinking") {
        "thinking"
    } else {
        ""
    }
}

/// An inline media block as the compact reference compaction produces, or "" when the block
/// carries no oversized inline image.
fn image_block_preview(block: &serde_json::Map<String, Value>) -> String {
    for (outer, inner) in [("image_url", "url"), ("file", "file_data")] {
        if let Some(reference) = block
            .get(outer)
            .and_then(|value| value.get(inner))
            .and_then(Value::as_str)
            .and_then(collapse_oversized_data_url_for_log)
        {
            return reference.to_string();
        }
    }
    String::new()
}

/// One separator-prefixed fragment, cut to what is left of the shared budget.
fn write_preview(out: &mut String, fragment: &str) {
    let mut remaining = MAX_MESSAGE_CONTENT_LEN.saturating_sub(out.len());
    if remaining == 0 {
        return;
    }
    if !out.is_empty() {
        out.push(' ');
        remaining -= 1;
    }
    if fragment.len() > remaining {
        out.push_str(&truncate_detail_text(fragment, remaining, ""));
    } else {
        out.push_str(fragment);
    }
}

/// Content that is a string, an array of blocks or any other JSON value, as one preview string
/// (Go `extractContent`). The whole array shares one budget, so neither many blocks nor one
/// oversized block can grow it past what the caller would cut anyway.
pub fn extract_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => collapse_oversized_data_url_for_log(text)
            .map_or_else(|| text.clone(), |reference| reference.to_string()),
        Some(Value::Array(blocks)) => {
            let mut out = String::new();
            for block in blocks {
                if out.len() >= MAX_MESSAGE_CONTENT_LEN {
                    out.push_str(" ...");
                    break;
                }
                let Some(block) = block.as_object() else {
                    continue;
                };
                let text_of = |key: &str| block.get(key).and_then(Value::as_str).unwrap_or("");
                match block_type(block) {
                    // Name only: the arguments are logged beside it as `name#hash8`.
                    "tool_use" => write_preview(
                        &mut out,
                        &format!("[tool_use {}]", truncate_detail_text(text_of("name"), 100, "...")),
                    ),
                    "tool_result" => write_preview(
                        &mut out,
                        &format!(
                            "[tool_result {}]",
                            truncate_detail_text(text_of("content"), 400, "...")
                        ),
                    ),
                    "thinking" => write_preview(
                        &mut out,
                        &format!(
                            "[thinking {}]",
                            truncate_detail_text(text_of("thinking"), 200, "...")
                        ),
                    ),
                    _ => {}
                }
                let preview = image_block_preview(block);
                if !preview.is_empty() {
                    write_preview(&mut out, &preview);
                }
                if let Some(text) = block.get("text").and_then(Value::as_str)
                    && collapse_oversized_data_url_for_log(text).is_none()
                {
                    write_preview(
                        &mut out,
                        &truncate_detail_text(text, MAX_MESSAGE_CONTENT_LEN, "..."),
                    );
                }
            }
            out
        }
        None | Some(Value::Null) => "<nil>".into(),
        Some(other) => other.to_string(),
    }
}

/// The last [`MAX_LOGGED_MESSAGES`] messages of an OpenAI-shaped request, truncated for the
/// detail row (Go `extractMessagesForLogging`).
pub fn extract_messages(messages: &[Value]) -> Vec<LoggedMessage> {
    let mut logged = messages
        .iter()
        .map(|message| {
            let tool_calls = message
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|calls| {
                    calls
                        .iter()
                        .map(|call| {
                            let text = |pointer: &str| {
                                call.pointer(pointer).and_then(Value::as_str).unwrap_or("")
                            };
                            tool_call_signature(text("/function/name"), text("/function/arguments"))
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            LoggedMessage {
                role: message
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                content: truncate_detail_text(
                    &extract_content(message.get("content")),
                    MAX_MESSAGE_CONTENT_LEN,
                    "...",
                ),
                tool_calls,
            }
        })
        .collect::<Vec<_>>();
    if logged.len() > MAX_LOGGED_MESSAGES {
        logged.drain(..logged.len() - MAX_LOGGED_MESSAGES);
    }
    logged
}
