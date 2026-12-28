use bytes::Bytes;
use busbar_core::{Error, Result};
use serde_json::{Value, json};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Chunk {
    Content(String),
    Done(i64, i64),
    Error(String),
    Other,
}

fn varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}
fn field(field: u8, wire: u8, payload: &[u8], out: &mut Vec<u8>) {
    varint(((field as u64) << 3) | wire as u64, out);
    if wire == 2 {
        varint(payload.len() as u64, out);
        out.extend_from_slice(payload);
    } else {
        out.extend_from_slice(payload);
    }
}
fn string(field_number: u8, value: &str, out: &mut Vec<u8>) {
    field(field_number, 2, value.as_bytes(), out)
}
fn message(field_number: u8, value: &[u8], out: &mut Vec<u8>) {
    field(field_number, 2, value, out)
}
fn read_varint(input: &[u8], offset: &mut usize) -> Option<u64> {
    let mut result = 0;
    let mut shift = 0;
    while *offset < input.len() && shift < 64 {
        let byte = input[*offset];
        *offset += 1;
        result |= u64::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}
fn fields(input: &[u8]) -> Vec<(u64, u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < input.len() {
        let Some(tag) = read_varint(input, &mut i) else {
            break;
        };
        let (wire, field) = (tag & 7, tag >> 3);
        let payload = match wire {
            0 => {
                let start = i;
                if read_varint(input, &mut i).is_none() {
                    break;
                }
                input[start..i].to_vec()
            }
            1 => {
                if input.len() - i < 8 {
                    break;
                }
                let b = input[i..i + 8].to_vec();
                i += 8;
                b
            }
            2 => {
                let Some(len) = read_varint(input, &mut i) else {
                    break;
                };
                let Ok(len) = usize::try_from(len) else { break };
                if input.len() - i < len {
                    break;
                }
                let b = input[i..i + len].to_vec();
                i += len;
                b
            }
            5 => {
                if input.len() - i < 4 {
                    break;
                }
                let b = input[i..i + 4].to_vec();
                i += 4;
                b
            }
            _ => break,
        };
        out.push((field, wire as u8, payload));
    }
    out
}
fn field_text(input: &[u8], target: u64) -> Option<String> {
    fields(input)
        .into_iter()
        .find(|(field, wire, _)| *field == target && *wire == 2)
        .and_then(|(_, _, value)| String::from_utf8(value).ok())
}

pub(super) fn request(api_key: &str, model: &str, messages: &[Value]) -> Vec<u8> {
    let mut metadata = Vec::new();
    for (n, v) in [
        (1, api_key),
        (2, "windsurf"),
        (3, "3.14.0"),
        (4, "3.14.0"),
        (5, &uuid::Uuid::new_v4().simple().to_string()),
        (6, "en-US"),
    ] {
        string(n, v, &mut metadata)
    }
    let mut out = Vec::new();
    message(1, &metadata, &mut out);
    string(2, &uuid::Uuid::new_v4().simple().to_string(), &mut out);
    let mut alias = Vec::new();
    string(1, model, &mut alias);
    message(3, &alias, &mut out);
    for raw in messages {
        let role = raw.get("role").and_then(Value::as_str).unwrap_or("user");
        let content = match raw.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(parts)) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect(),
            _ => String::new(),
        };
        let mut msg = Vec::new();
        string(1, role, &mut msg);
        string(2, &content, &mut msg);
        if let Some(id) = raw.get("tool_call_id").and_then(Value::as_str) {
            string(3, id, &mut msg);
        }
        message(4, &msg, &mut out);
    }
    out
}
/// Builds the server frames the contract tests replay; production only decodes them.
#[cfg(test)]
pub(crate) fn content_frame(text: &str) -> Bytes {
    let mut content = Vec::new();
    string(1, text, &mut content);
    let mut chunk = Vec::new();
    message(1, &content, &mut chunk);
    frame(&chunk)
}
#[cfg(test)]
pub(crate) fn done_frame(prompt: u64, completion: u64) -> Bytes {
    let mut stats = Vec::new();
    varint(8, &mut stats);
    varint(prompt, &mut stats);
    varint(16, &mut stats);
    varint(completion, &mut stats);
    let mut done = Vec::new();
    message(1, &stats, &mut done);
    let mut chunk = Vec::new();
    message(3, &done, &mut chunk);
    frame(&chunk)
}
pub(crate) fn frame(payload: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    Bytes::from(out)
}
pub(super) fn decode(input: &[u8]) -> Chunk {
    for (field, wire, payload) in fields(input) {
        if wire != 2 {
            continue;
        }
        match field {
            1 => {
                if let Some(text) = field_text(&payload, 1).filter(|s| !s.is_empty()) {
                    return Chunk::Content(text);
                }
            }
            3 => {
                let usage = fields(&payload)
                    .into_iter()
                    .find(|(f, w, _)| *f == 1 && *w == 2)
                    .map(|(_, _, b)| b)
                    .unwrap_or_default();
                let mut p = 0;
                let mut c = 0;
                for (f, w, b) in fields(&usage) {
                    if w == 0 {
                        let mut offset = 0;
                        if let Some(v) = read_varint(&b, &mut offset) {
                            if f == 1 {
                                p = v as i64
                            } else if f == 2 {
                                c = v as i64
                            }
                        }
                    }
                }
                return Chunk::Done(p, c);
            }
            4 => {
                return Chunk::Error(
                    field_text(&payload, 1).unwrap_or_else(|| "unknown windsurf error".into()),
                );
            }
            _ => (),
        }
    }
    Chunk::Other
}
pub(super) type GrpcFrame = (u8, Vec<u8>);
pub(super) fn frames(input: &[u8]) -> Result<(Vec<GrpcFrame>, usize)> {
    let mut out = Vec::new();
    let mut offset = 0;
    while input.len().saturating_sub(offset) >= 5 {
        let flag = input[offset];
        let len = u32::from_be_bytes(
            input[offset + 1..offset + 5]
                .try_into()
                .map_err(|_| Error::bad_request("invalid gRPC frame length"))?,
        ) as usize;
        if input.len() - offset - 5 < len {
            break;
        }
        out.push((flag, input[offset + 5..offset + 5 + len].to_vec()));
        offset += 5 + len;
    }
    Ok((out, offset))
}
pub(super) fn grpc_error(trailer: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(trailer);
    let status = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("grpc-status:").map(str::trim));
    if status.is_some_and(|v| v != "0") {
        Some(
            text.lines()
                .find_map(|line| {
                    line.trim()
                        .strip_prefix("grpc-message:")
                        .map(|v| v.trim().to_owned())
                })
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| format!("gRPC status {}", status.unwrap_or_default())),
        )
    } else {
        None
    }
}
pub(super) fn error_json(message: &str) -> Value {
    json!({"error":{"message":message,"type":"windsurf_error","code":"upstream_error"}})
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protobuf_request_and_chunk_roundtrip() {
        let input = request("k", "m", &[json!({"role":"user","content":"hi"})]);
        assert!(input.windows(2).any(|w| w == b"hi"));
        let mut text = Vec::new();
        string(1, "Hello", &mut text);
        let mut chunk = Vec::new();
        message(1, &text, &mut chunk);
        assert_eq!(decode(&chunk), Chunk::Content("Hello".into()));
        let framed = frame(&chunk);
        let (frames, used) = frames(&framed).expect("frame parses");
        assert_eq!(used, framed.len());
        assert_eq!(decode(&frames[0].1), Chunk::Content("Hello".into()));
    }
}
