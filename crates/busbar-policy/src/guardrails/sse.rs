//! SSE event helpers for the outbound tap: events are decoded, their
//! model-visible text extracted, and re-encoded from the masked result. Every
//! other line of an event (name, id, comment) is carried over untouched.

use serde_json::{Map, Value};

const SEPARATOR: &[u8] = b"\n\n";
const ANTHROPIC_DELTA_KEYS: [&str; 3] = ["text", "thinking", "partial_json"];

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn normalize_crlf(buf: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len());
    let mut i = 0;
    while i < buf.len() {
        if buf[i] == b'\r' && buf.get(i + 1) == Some(&b'\n') {
            i += 1;
            continue;
        }
        out.push(buf[i]);
        i += 1;
    }
    out
}

/// Split the first complete event off an accumulated buffer (CRLF normalised).
/// `None` means the buffer holds no complete event yet.
pub(crate) fn next_sse_event(buf: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let normalized = normalize_crlf(buf);
    let idx = find(&normalized, SEPARATOR)?;
    let end = idx + SEPARATOR.len();
    Some((normalized[..end].to_vec(), normalized[end..].to_vec()))
}

fn lines(event: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut end = event.len();
    while end > 0 && event[end - 1] == b'\n' {
        end -= 1;
    }
    event[..end].split(|b| *b == b'\n')
}

fn cut(line: &[u8]) -> (&[u8], Option<&[u8]>) {
    match line.iter().position(|b| *b == b':') {
        Some(i) => (&line[..i], Some(&line[i + 1..])),
        None => (line, None),
    }
}

/// The joined data fields of an event, which is what a scanner judges. `None`
/// when the event carries no data field.
pub(crate) fn sse_payload(event: &[u8]) -> Option<Vec<u8>> {
    let mut fields: Vec<&[u8]> = Vec::new();
    for line in lines(event) {
        if line.starts_with(b":") {
            continue;
        }
        if let (b"data", Some(value)) = cut(line) {
            fields.push(value.strip_prefix(b" ").unwrap_or(value));
        }
    }
    if fields.is_empty() {
        return None;
    }
    Some(fields.join(&b'\n'))
}

/// The event's non-data lines, so the envelope can be rebuilt around a masked payload.
pub(crate) fn split_event_prefix(event: &[u8]) -> Vec<u8> {
    let mut prefix = Vec::new();
    for line in lines(event) {
        if !line.starts_with(b":") && matches!(cut(line), (b"data", Some(_))) {
            continue;
        }
        prefix.extend_from_slice(line);
        prefix.push(b'\n');
    }
    prefix
}

/// Write a masked payload back into an event's envelope.
pub(crate) fn rebuild_event(prefix: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(prefix.len() + payload.len() + 16);
    out.extend_from_slice(prefix);
    out.extend_from_slice(b"data: ");
    out.extend_from_slice(payload);
    out.extend_from_slice(b"\n\n");
    out
}

/// Decode one event's JSON payload; `None` for a sentinel (`[DONE]`) or anything
/// that is not a JSON object.
pub(crate) fn decode_payload(payload: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(payload) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

/// The strings a policy judges, in document order: the delta content of an
/// OpenAI or Responses chunk, or the text delta of an Anthropic one. Only those
/// are judged: a whole-payload scan would redact metadata the client needs.
pub(crate) fn payload_text(payload: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(Value::Array(choices)) = payload.get("choices") {
        for choice in choices {
            if let Some(Value::String(t)) = choice.pointer("/delta/content") {
                out.push(t.clone());
            }
        }
    }
    if let Some(Value::String(t)) = payload.get("content_block").and_then(|b| b.get("text")) {
        out.push(t.clone());
    }
    match payload.get("delta") {
        Some(Value::String(d)) => out.push(d.clone()),
        Some(Value::Object(d)) => {
            for k in ANTHROPIC_DELTA_KEYS {
                if let Some(Value::String(t)) = d.get(k) {
                    out.push(t.clone());
                }
            }
        }
        _ => {}
    }
    out
}

/// Write replacement strings back in the order [`payload_text`] returned them.
pub(crate) fn set_payload_text(payload: &mut Map<String, Value>, values: &[String]) {
    let mut it = values.iter();
    let mut next = || it.next().cloned().unwrap_or_default();
    if let Some(Value::Array(choices)) = payload.get_mut("choices") {
        for choice in choices {
            if let Some(slot @ Value::String(_)) = choice.pointer_mut("/delta/content") {
                *slot = Value::String(next());
            }
        }
    }
    if let Some(slot @ Value::String(_)) = payload
        .get_mut("content_block")
        .and_then(|b| b.get_mut("text"))
    {
        *slot = Value::String(next());
    }
    match payload.get_mut("delta") {
        Some(d @ Value::String(_)) => *d = Value::String(next()),
        Some(Value::Object(d)) => {
            for k in ANTHROPIC_DELTA_KEYS {
                if let Some(slot @ Value::String(_)) = d.get_mut(k) {
                    *slot = Value::String(next());
                }
            }
        }
        _ => {}
    }
}

/// Distribute a masked window back across the frames that produced it.
///
/// The change is located once (common prefix, replacement, common suffix) and
/// the replacement goes whole to the one frame the change begins in, so a
/// redaction is never chopped across two frames.
pub fn remap(original: &str, masked: &str, spans: &[usize]) -> Vec<String> {
    let (o, m) = (original.as_bytes(), masked.as_bytes());
    let prefix = common_prefix_len(o, m);
    let suffix = common_suffix_len(o, m, prefix);
    let replacement = &m[prefix..m.len() - suffix];
    let tail_start = o.len() - suffix;
    let tail = &o[tail_start..];

    let mut out: Vec<Vec<u8>> = Vec::with_capacity(spans.len());
    let mut replacement_frame: Option<usize> = None;
    let mut pos = 0usize;
    for (i, &size) in spans.iter().enumerate() {
        let end = (pos + size).min(o.len());
        if replacement_frame.is_none() && end > prefix {
            replacement_frame = Some(i);
        }
        let end = end.max(pos);
        let mut b = Vec::new();
        b.extend_from_slice(&o[pos..prefix.clamp(pos, end)]);
        if replacement_frame == Some(i) {
            b.extend_from_slice(replacement);
        }
        if end > tail_start {
            let from = pos.saturating_sub(tail_start).min(tail.len());
            let to = (end - tail_start).min(tail.len());
            b.extend_from_slice(&tail[from..to.max(from)]);
        }
        out.push(b);
        pos = end;
    }
    if replacement_frame.is_none()
        && let Some(last) = out.last_mut()
    {
        last.extend_from_slice(replacement);
    }
    // Replacement text is spliced whole and frames are cut on the original
    // frame boundaries, which are char boundaries of the original text.
    out.into_iter()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect()
}

fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

fn common_suffix_len(a: &[u8], b: &[u8], prefix: usize) -> usize {
    let mut n = 0;
    while prefix + n < a.len().min(b.len()) && a[a.len() - 1 - n] == b[b.len() - 1 - n] {
        n += 1;
    }
    n
}
