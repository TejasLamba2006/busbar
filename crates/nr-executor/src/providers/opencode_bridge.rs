//! The execute bridge and the reasoning-alias lift (Go `opencode_execute_bridge.go`,
//! `opencode_reasoning.go`).
//!
//! Some models can only emit calls to *declared* tool names (glm narrates and stops instead of
//! calling an undeclared one). Such models are told to wrap a caller tool call as the declared
//! `execute` tool with code `CALL_TOOL <tool-name> <json-arguments>`; the bridge rewrites that
//! back into a plain call to the caller's tool name on the way out, so the client only ever
//! sees its own spelling.

use std::collections::BTreeMap;

use bytes::Bytes;
use futures::StreamExt;
use serde_json::{Value, json};

use super::opencode_lane::RawStream;

const CALL_TOOL_PREFIX: &str = "CALL_TOOL ";

/// Go `parseOpenCodeCallTool`: a tool name followed by a valid JSON argument object. Anything
/// else is left alone so a genuine Code Mode `execute` call passes through verbatim.
pub(crate) fn parse_call_tool(code: &str) -> Option<(String, String)> {
    let trimmed = code.trim();
    let rest = trimmed.strip_prefix(CALL_TOOL_PREFIX)?.trim();
    let rest = rest.trim().trim_matches('`');
    let separator = rest.find([' ', '\t'])?;
    let (tool, args) = (&rest[..separator], rest[separator + 1..].trim());
    if tool.is_empty() || serde_json::from_str::<Value>(args).is_err() {
        return None;
    }
    Some((tool.to_owned(), args.to_owned()))
}

/// Go `codeFromArgumentsJSON`: the `{"code": ...}` payload of an `execute` call.
fn code_from_arguments(raw: &str) -> String {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|value| value.get("code").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

/// Go `bridgeOpenCodeExecuteToolCallsJSON`: rewrites `execute`/CALL_TOOL calls in a
/// non-streaming completion. The input is returned untouched when nothing matches.
pub(crate) fn bridge_json(data: &[u8]) -> Vec<u8> {
    let Ok(mut object) = serde_json::from_slice::<Value>(data) else {
        return data.to_vec();
    };
    let mut changed = false;
    for choice in object
        .get_mut("choices")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let calls = choice
            .pointer_mut("/message/tool_calls")
            .and_then(Value::as_array_mut);
        for call in calls.into_iter().flatten() {
            let Some(function) = call
                .get_mut("function")
                .filter(|function| function["name"] == "execute")
            else {
                continue;
            };
            let raw = function
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if let Some((tool, args)) = parse_call_tool(&code_from_arguments(&raw)) {
                function["name"] = Value::String(tool);
                function["arguments"] = Value::String(args);
                changed = true;
            }
        }
    }
    if !changed {
        return data.to_vec();
    }
    serde_json::to_vec(&object).unwrap_or_else(|_| data.to_vec())
}

/// One execute-wrapped call whose fragments are held back until the call settles, then either
/// rewritten (CALL_TOOL) or replayed verbatim.
#[derive(Default)]
struct Pending {
    choice_index: i64,
    call_index: i64,
    id: String,
    arguments: String,
    raw_lines: Vec<String>,
}

fn pending_key(choice_index: i64, call_index: i64) -> i64 {
    choice_index * 10_000 + call_index
}

/// Go `openCodeExecuteBridgeWriter`: lines without `tool_calls` pass through byte-for-byte;
/// `tool_calls` fragments of an `execute` call are held until the stream finishes (`[DONE]`) and
/// then emitted as one complete rewritten call each, with a held finish line kept last.
#[derive(Default)]
pub(crate) struct ExecuteBridge {
    line_buf: Vec<u8>,
    pending: BTreeMap<i64, Pending>,
    finished: bool,
    /// Newlines at the tail of what was written: a data line ended with a single `\n` still
    /// belongs to the current event, so `[DONE]` right after it would merge into its payload and
    /// the OpenAI SDK fails with "Extra data".
    trailing_nl: u8,
    out: Vec<u8>,
}

impl ExecuteBridge {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feeds bytes; returns what is ready for the client.
    pub(crate) fn write(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.line_buf.extend_from_slice(bytes);
        while let Some(newline) = self.line_buf.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.line_buf.drain(..=newline).collect();
            self.write_line(&String::from_utf8_lossy(&line));
        }
        std::mem::take(&mut self.out)
    }

    /// End of stream: a trailing partial line and any call still held go out rather than being lost.
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        if !self.line_buf.is_empty() {
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.line_buf)).into_owned();
            self.raw(&line);
        }
        if !self.finished {
            self.flush_pending();
        }
        std::mem::take(&mut self.out)
    }

    fn write_line(&mut self, line: &str) {
        let Some(payload) = data_payload(line) else {
            return self.raw(line);
        };
        if payload == "[DONE]" {
            self.flush_pending();
            self.finished = true;
            // The sentinel is its own SSE event.
            match self.trailing_nl {
                0 => self.raw("\n\n"),
                1 => self.raw("\n"),
                _ => {}
            }
            return self.raw(line);
        }
        let Ok(chunk) = serde_json::from_str::<Value>(&payload) else {
            return self.raw(line);
        };
        let mut hold = false;
        let choices = chunk
            .get("choices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (position, choice) in choices.iter().enumerate() {
            let calls = choice
                .pointer("/delta/tool_calls")
                .and_then(Value::as_array)
                .filter(|calls| !calls.is_empty());
            let Some(calls) = calls else {
                if choice
                    .get("finish_reason")
                    .is_some_and(|reason| !reason.is_null())
                    && !self.pending.is_empty()
                {
                    // Hold the finish line until the held calls are flushed ahead of it,
                    // keeping finish_reason last as clients expect.
                    let key = -1 - position as i64;
                    self.pending.insert(
                        key,
                        Pending {
                            choice_index: key,
                            raw_lines: vec![line.to_owned()],
                            ..Pending::default()
                        },
                    );
                    hold = true;
                }
                continue;
            };
            let choice_index = choice.get("index").and_then(Value::as_i64).unwrap_or(0);
            for fragment in calls {
                let call_index = fragment.get("index").and_then(Value::as_i64).unwrap_or(0);
                let key = pending_key(choice_index, call_index);
                let function = fragment
                    .get("function")
                    .filter(|function| function.is_object());
                let name = function
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if name == "execute" {
                    let id = fragment
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    self.pending.insert(
                        key,
                        Pending {
                            choice_index,
                            call_index,
                            id,
                            ..Pending::default()
                        },
                    );
                }
                if self.pending.contains_key(&key) {
                    if !name.is_empty() && name != "execute" {
                        // A different call reused the index: replay what was held and pass this
                        // fragment through untouched.
                        if let Some(entry) = self.pending.remove(&key) {
                            self.replay(&entry);
                        }
                        continue;
                    }
                    let entry = self.pending.get_mut(&key).expect("held call present");
                    if let Some(arguments) = function
                        .and_then(|function| function.get("arguments"))
                        .and_then(Value::as_str)
                    {
                        entry.arguments.push_str(arguments);
                    }
                    entry.raw_lines.push(line.to_owned());
                    hold = true;
                }
            }
        }
        if !hold {
            self.raw(line);
        }
    }

    fn raw(&mut self, line: &str) {
        self.out.extend_from_slice(line.as_bytes());
        // Count the newlines at the tail, capped at two; an all-newline write adds to the run.
        let trail = line
            .bytes()
            .rev()
            .take_while(|byte| *byte == b'\n')
            .count()
            .min(2) as u8;
        self.trailing_nl = if trail as usize == line.len() {
            (self.trailing_nl + trail).min(2)
        } else {
            trail
        };
    }

    fn replay(&mut self, entry: &Pending) {
        for line in &entry.raw_lines {
            self.raw(line);
        }
    }

    /// Emits every held call: rewritten when its assembled code parses as the CALL_TOOL
    /// convention, verbatim otherwise. Held finish lines (negative keys) go last.
    fn flush_pending(&mut self) {
        let entries = std::mem::take(&mut self.pending);
        for (key, entry) in entries.into_iter().rev() {
            if key < 0 {
                self.raw(&entry.raw_lines[0]);
            } else if let Some((tool, args)) =
                parse_call_tool(&code_from_arguments(&entry.arguments))
            {
                self.write_rewritten(&entry, &tool, &args);
            } else {
                self.replay(&entry);
            }
        }
    }

    fn write_rewritten(&mut self, entry: &Pending, tool: &str, args: &str) {
        let id = if entry.id.is_empty() {
            format!("call_{tool}")
        } else {
            entry.id.clone()
        };
        let fragment = json!({"index": entry.call_index, "id": id, "type": "function", "function": {"name": tool, "arguments": args}});
        let chunk = json!({
            "object": "chat.completion.chunk",
            "choices": [{"index": entry.choice_index, "delta": {"tool_calls": [fragment]}}],
        });
        self.raw(&format!("data: {chunk}\n\n"));
    }
}

fn data_payload(line: &str) -> Option<String> {
    line.trim_end_matches(['\r', '\n'])
        .strip_prefix("data:")
        .map(|payload| payload.trim().to_owned())
}

/// The bridge over a whole stream (a strict model's streaming `execute` call is rewritten).
pub(crate) fn bridge_stream(upstream: RawStream) -> RawStream {
    Box::pin(async_stream::stream! {
        let mut bridge = ExecuteBridge::new();
        let mut upstream = upstream;
        while let Some(chunk) = upstream.next().await {
            match chunk {
                Ok(chunk) => {
                    let out = bridge.write(&chunk);
                    if !out.is_empty() { yield Ok(Bytes::from(out)); }
                }
                Err(error) => { yield Err(error); return; }
            }
        }
        let rest = bridge.finish();
        if !rest.is_empty() { yield Ok(Bytes::from(rest)); }
    })
}

// ---- reasoning aliases (Go opencode_reasoning.go) ----

/// Go `reasoningTextFromDeltaMap`: `reasoning_content`, then `reasoning`, then
/// `reasoning_details[]` (bare strings or text/content objects), joined with no separator.
pub(crate) fn reasoning_text_from_delta(delta: &Value) -> String {
    for key in ["reasoning_content", "reasoning"] {
        if let Some(text) = delta
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        {
            return text.to_owned();
        }
    }
    let Some(details) = delta.get("reasoning_details").and_then(Value::as_array) else {
        return String::new();
    };
    let mut out = String::new();
    for detail in details {
        match detail {
            Value::String(text) => out.push_str(text),
            Value::Object(object) => {
                for key in ["text", "content"] {
                    if let Some(text) = object
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        out.push_str(text);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Go `liftReasoningAliasesPayload`: adds the canonical `reasoning_content` when an upstream
/// streams the vendor aliases instead (the free lane's MiMo route: `reasoning` +
/// `reasoning_details[]`). Only ever adds, and never touches a delta that already carries
/// `reasoning_content`. Payloads without an alias field are returned untouched, unparsed.
pub(crate) fn lift_reasoning_aliases_payload(payload: &[u8]) -> Vec<u8> {
    if !payload.windows(10).any(|window| window == br#""reasoning"#) {
        return payload.to_vec();
    }
    let Ok(mut chunk) = serde_json::from_slice::<Value>(payload) else {
        return payload.to_vec();
    };
    let mut changed = false;
    for choice in chunk
        .get_mut("choices")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let Some(delta) = choice.get_mut("delta").filter(|delta| delta.is_object()) else {
            continue;
        };
        if delta
            .get("reasoning_content")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
        {
            continue;
        }
        let text = reasoning_text_from_delta(delta);
        if !text.is_empty() {
            delta["reasoning_content"] = Value::String(text);
            changed = true;
        }
    }
    if !changed {
        return payload.to_vec();
    }
    serde_json::to_vec(&chunk).unwrap_or_else(|_| payload.to_vec())
}

/// [`lift_reasoning_aliases_payload`] over every `data: ` line of an SSE chunk (Go
/// `ssePayloadPatchReader.patchLine`): a line whose payload needs no lift is kept byte for byte.
pub(crate) fn lift_reasoning_aliases_sse(chunk: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(chunk);
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let Some(payload) = trimmed.strip_prefix("data: ") else {
            out.push_str(line);
            continue;
        };
        let lifted = lift_reasoning_aliases_payload(payload.as_bytes());
        if lifted == payload.as_bytes() {
            out.push_str(line);
        } else {
            out.push_str("data: ");
            out.push_str(&String::from_utf8_lossy(&lifted));
            out.push_str(&line[trimmed.len()..]);
        }
    }
    out.into_bytes()
}
