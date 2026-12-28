//! StreamGenerate response lines: `)]}'` framing, byte-count lines, and `wrb.fr` envelopes
//! whose payload carries the answer so far.

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static MODEL_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{14,16}$").expect("static pattern"));
static CODE_TRACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)```[a-z0-9_+-]*\?code_(?:reference|stdout|stderr)&code_event_index=\d+[^\n]*\n([\s\S]*?)```\s*")
        .expect("static pattern")
});

#[derive(Debug, Default, Clone)]
pub struct Frame {
    #[expect(dead_code, reason = "Go StreamGenerate frame retains response channel ID")]
    pub rcid: String,
    pub text: String,
    pub thoughts: String,
    pub done: bool,
}

/// A failure reported inside an otherwise HTTP-200 stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub status: u16,
    pub kind: &'static str,
    pub message: String,
    pub raw: String,
}

#[derive(Debug, Default, Clone)]
pub struct Line {
    pub cid: String,
    pub rid: String,
    pub context_token: String,
    pub served_model_id: String,
    pub served_model_label: String,
    pub started: bool,
    pub stream_end: bool,
    pub frames: Vec<Frame>,
    pub rpc_error: Option<RpcError>,
}

/// Reads a field of Google's positional-array protobuf-JSON: either the dense array slot, or
/// (for trailing fields) the 1-based key in a sparse trailing object.
pub fn jspb_field(arr: &[Value], index: usize) -> Option<&Value> {
    let last = arr.len().checked_sub(1)?;
    if let Some(value) = arr.get(index).filter(|value| !value.is_null())
        && (index < last || !value.is_object())
    {
        return Some(value);
    }
    arr[last].as_object()?.get(&(index + 1).to_string())
}

/// `Ok(None)` is a line that carries nothing (framing, byte count, keep-alive).
pub fn parse_line(line: &str) -> Result<Option<Line>, String> {
    let text = line.trim();
    if text.is_empty()
        || text == ")]}'"
        || text == ")]}"
        || text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Ok(None);
    }
    let outer: Vec<Value> = serde_json::from_str(text)
        .map_err(|error| format!("gemini-web: parse stream frame: {error}"))?;
    let mut result = Line::default();
    for part in &outer {
        let Some(part) = part.as_array().filter(|part| !part.is_empty()) else {
            continue;
        };
        match part[0].as_str().unwrap_or_default() {
            "er" => {
                result.rpc_error = Some(classify_rpc_error(error_code(part), part));
                continue;
            }
            "e" => {
                result.stream_end = true;
                continue;
            }
            "wrb.fr" => {}
            _ => continue,
        }
        let Some(payload) = part.get(2).and_then(Value::as_str) else {
            continue;
        };
        let payload: Vec<Value> = serde_json::from_str(payload)
            .map_err(|error| format!("gemini-web: parse stream payload: {error}"))?;
        read_payload(&mut result, &payload);
    }
    Ok(Some(result))
}

fn read_payload(line: &mut Line, payload: &[Value]) {
    if let Some(ids) = jspb_field(payload, 1).and_then(Value::as_array) {
        if let Some(cid) = ids
            .first()
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            line.cid = cid.to_owned();
        }
        if let Some(rid) = ids
            .get(1)
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            line.rid = rid.to_owned();
        }
    }
    if let Some(token) = jspb_field(payload, 25)
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    {
        line.context_token = token.to_owned();
    }
    if jspb_field(payload, 2).is_some_and(Value::is_object) {
        line.started = true;
    }
    if let Some(id) = jspb_field(payload, 39)
        .and_then(Value::as_str)
        .filter(|id| MODEL_ID.is_match(id))
    {
        line.served_model_id = id.to_owned();
        if let Some(label) = jspb_field(payload, 42).and_then(Value::as_str) {
            line.served_model_label = label.to_owned();
        }
    }
    let Some(candidates) = jspb_field(payload, 4).and_then(Value::as_array) else {
        return;
    };
    for candidate in candidates {
        let Some(candidate) = candidate.as_array() else {
            continue;
        };
        let mut frame = Frame {
            rcid: candidate
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            text: candidate
                .get(1)
                .and_then(Value::as_array)
                .and_then(|parts| parts.first())
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            ..Frame::default()
        };
        if let Some(thoughts) = jspb_field(candidate, 37)
            .and_then(Value::as_array)
            .and_then(|thoughts| thoughts.first())
            .and_then(Value::as_array)
            .and_then(|first| first.first())
            .and_then(Value::as_str)
        {
            frame.thoughts = thoughts.to_owned();
        }
        if let Some(state) = jspb_field(candidate, 8).and_then(Value::as_array)
            && state
                .first()
                .and_then(Value::as_f64)
                .is_some_and(|code| code as i64 == 2)
        {
            frame.done = true;
        }
        let (text, thoughts) = sanitize_candidate(&frame.text, &frame.thoughts);
        frame.text = text;
        frame.thoughts = thoughts;
        line.frames.push(frame);
    }
}

/// Moves the sandbox trace Gemini inlines (`?code_reference` / `?code_stdout` fences) out of the
/// answer and onto the reasoning channel.
pub fn sanitize_candidate(text: &str, thoughts: &str) -> (String, String) {
    if text.is_empty() {
        return (String::new(), thoughts.to_owned());
    }
    if !text.contains("?code_") {
        return (text.to_owned(), thoughts.to_owned());
    }
    let mut thoughts = thoughts.to_owned();
    for capture in CODE_TRACE.captures_iter(text) {
        let block = capture[1].trim();
        if block.is_empty() {
            continue;
        }
        if !thoughts.is_empty() {
            thoughts.push('\n');
        }
        thoughts.push_str(block);
    }
    (CODE_TRACE.replace_all(text, "").trim().to_owned(), thoughts)
}

fn error_code(entry: &[Value]) -> i64 {
    entry
        .iter()
        .skip(1)
        .rev()
        .filter_map(Value::as_f64)
        .find(|code| *code > 0.0)
        .map(|code| code as i64)
        .unwrap_or(0)
}

/// Maps an upstream RPC code onto the status the router acts on.
pub fn classify_rpc_error(code: i64, raw: &[Value]) -> RpcError {
    let mut snippet = Value::Array(raw.to_vec()).to_string();
    if snippet.len() > 200 {
        let mut cut = 200;
        while !snippet.is_char_boundary(cut) {
            cut -= 1;
        }
        snippet.truncate(cut);
    }
    let (status, kind, message) = match code {
        1037 | 1060 => (
            429,
            "rate_limit_error",
            format!("gemini-web upstream rate limit (code {code})"),
        ),
        1050 | 1052 => (
            400,
            "model_invalid",
            format!("gemini-web rejected the requested model (code {code})"),
        ),
        1016 => (
            401,
            "upstream_auth_error",
            "gemini-web session was refused (code 1016)".to_owned(),
        ),
        401 | 403 => (
            code as u16,
            "upstream_auth_error",
            format!("gemini-web auth error {code}: {snippet}"),
        ),
        _ => (
            502,
            "upstream_error",
            format!("gemini-web upstream error (code {code})"),
        ),
    };
    RpcError {
        code,
        status,
        kind,
        message,
        raw: snippet,
    }
}
