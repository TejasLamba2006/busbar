use super::engine::Engine;
use super::sse::next_sse_event;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;

pub const PLACEHOLDER_PREFIX: &str = "{{";
pub const PLACEHOLDER_SUFFIX: &str = "}}";

/// The longest plausible placeholder: bounds how much of a stream is held back.
const MAX_PLACEHOLDER_LEN: usize = 32;

/// Masking is switched on but cannot run: the request is held back (503),
/// never sent as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskingUnavailable;

impl fmt::Display for MaskingUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("masking is enabled but unavailable")
    }
}

impl std::error::Error for MaskingUnavailable {}

/// What the gateway keeps about a masked value: kind, length and a recognisable
/// head. Never the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaskRecord {
    pub kind: String,
    pub length: usize,
    pub first_rune: String,
}

impl fmt::Display for MaskRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({} chars, starts {})",
            self.kind, self.length, self.first_rune
        )
    }
}

/// Replaces detected values with stable, reversible placeholders and puts them
/// back. A placeholder derives from the value's SHA-256, so the same value gets
/// the same placeholder on every request and the prompt cache stays valid.
#[derive(Debug, Clone)]
pub struct Masker {
    engine: Engine,
    by_placeholder: HashMap<String, String>,
    records: Vec<MaskRecord>,
}

impl Masker {
    pub fn new(engine: Engine) -> Self {
        Self {
            engine,
            by_placeholder: HashMap::new(),
            records: Vec::new(),
        }
    }

    /// Whether there is an engine to find values with. A disabled Masker means
    /// "masking cannot run", not "there is nothing to mask".
    pub fn enabled(&self) -> bool {
        self.engine.enabled()
    }

    /// Replace every detected value with its placeholder.
    pub fn mask(&mut self, text: &str) -> String {
        if !self.enabled() || text.is_empty() {
            return text.to_owned();
        }
        let spans = self.spans(text);
        if spans.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (start, end, kind) in spans {
            if start < cursor || end > text.len() || start >= end {
                continue;
            }
            let (Some(before), Some(value)) = (text.get(cursor..start), text.get(start..end))
            else {
                continue;
            };
            let placeholder = self.placeholder_for(&kind, value);
            out.push_str(before);
            out.push_str(&placeholder);
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        out
    }

    /// Replace every placeholder with the value it stands for.
    pub fn unmask(&self, text: &str) -> String {
        if text.is_empty() || self.by_placeholder.is_empty() {
            return text.to_owned();
        }
        let mut out = text.to_owned();
        for (placeholder, value) in &self.by_placeholder {
            if out.contains(placeholder.as_str()) {
                out = out.replace(placeholder.as_str(), value);
            }
        }
        out
    }

    /// [`Masker::unmask`] over raw bytes, so a chunk that ends mid-character is
    /// relayed byte for byte.
    pub fn unmask_bytes(&self, text: &[u8]) -> Vec<u8> {
        let mut out = text.to_vec();
        if out.is_empty() {
            return out;
        }
        for (placeholder, value) in &self.by_placeholder {
            out = replace_bytes(&out, placeholder.as_bytes(), value.as_bytes());
        }
        out
    }

    /// What the gateway keeps about this request's masking; never a value.
    pub fn records(&self) -> &[MaskRecord] {
        &self.records
    }

    pub(crate) fn has_placeholders(&self) -> bool {
        !self.by_placeholder.is_empty()
    }

    /// Detected values, sorted and de-overlapped: the longest match at a
    /// position wins and no span is rewritten twice.
    fn spans(&self, text: &str) -> Vec<(usize, usize, String)> {
        let decision = self.engine.scan(text);
        let mut findings = decision.findings;
        findings.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
        let mut out = Vec::with_capacity(findings.len());
        let mut cursor: Option<usize> = None;
        for f in findings {
            if cursor.is_some_and(|c| f.start < c) || f.end > text.len() || f.start >= f.end {
                continue;
            }
            cursor = Some(f.end);
            out.push((f.start, f.end, f.entity));
        }
        out
    }

    fn placeholder_for(&mut self, kind: &str, value: &str) -> String {
        let sum = Sha256::digest(value.as_bytes());
        let kind = normalise_kind(kind);
        let placeholder = format!(
            "{PLACEHOLDER_PREFIX}{kind}_{}{PLACEHOLDER_SUFFIX}",
            hex::encode(&sum[..4])
        );
        if !self.by_placeholder.contains_key(&placeholder) {
            self.by_placeholder
                .insert(placeholder.clone(), value.to_owned());
            self.records.push(MaskRecord {
                kind,
                length: value.len(),
                first_rune: first_runes(value),
            });
        }
        placeholder
    }
}

fn normalise_kind(entity: &str) -> String {
    let k: String = entity
        .chars()
        .map(|c| if c == ' ' || c == '-' { '_' } else { c })
        .collect::<String>()
        .to_uppercase();
    if k.is_empty() { "SECRET".to_owned() } else { k }
}

/// The head of a value, kept for recognition; empty for anything at or under the
/// keep-length because that would reveal the whole value.
fn first_runes(value: &str) -> String {
    const MAX_RUNES: usize = 4;
    let mut it = value.chars();
    let head: String = it.by_ref().take(MAX_RUNES).collect();
    if it.next().is_none() {
        String::new()
    } else {
        format!("{head}…")
    }
}

fn replace_bytes(hay: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    if needle.is_empty() || hay.len() < needle.len() {
        return hay.to_vec();
    }
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// Replace every detected value in a decoded payload (map keys included) with
/// its placeholder. The same Masker restores the reply.
///
/// `None` or a disabled Masker is a policy failure the caller answers with 503.
pub fn mask_json(payload: Value, masker: Option<&mut Masker>) -> Result<Value, MaskingUnavailable> {
    let Some(masker) = masker.filter(|m| m.enabled()) else {
        return Err(MaskingUnavailable);
    };
    Ok(mask_value(payload, masker))
}

fn mask_value(v: Value, masker: &mut Masker) -> Value {
    match v {
        Value::String(s) => Value::String(masker.mask(&s)),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, val) in map {
                let key = masker.mask(&k);
                out.insert(key, mask_value(val, masker));
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|x| mask_value(x, masker)).collect())
        }
        other => other,
    }
}

/// Replace every placeholder in a decoded payload with its value. A missing
/// Masker, or one that recorded nothing, returns the payload unchanged.
pub fn unmask_json(payload: Value, masker: Option<&Masker>) -> Value {
    match masker {
        Some(m) if m.has_placeholders() => unmask_value(payload, m),
        _ => payload,
    }
}

fn unmask_value(v: Value, masker: &Masker) -> Value {
    match v {
        Value::String(s) => Value::String(masker.unmask(&s)),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, val) in map {
                out.insert(masker.unmask(&k), unmask_value(val, masker));
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|x| unmask_value(x, masker)).collect())
        }
        other => other,
    }
}

/// How many trailing bytes might be the start of a placeholder still arriving.
/// Bounded by the longest plausible placeholder, so the hold is a decision, not
/// an unbounded buffer.
pub fn hold_partial_placeholder(buf: &[u8]) -> usize {
    let limit = buf.len().min(MAX_PLACEHOLDER_LEN);
    let prefix = PLACEHOLDER_PREFIX.as_bytes();
    let Some(open) = buf.windows(prefix.len()).rposition(|w| w == prefix) else {
        return 0;
    };
    if open < buf.len() - limit {
        return 0;
    }
    let tail = &buf[open..];
    if tail.windows(2).any(|w| w == PLACEHOLDER_SUFFIX.as_bytes()) {
        return 0;
    }
    tail.len()
}

/// Restores placeholders in a response body, streamed or not. Buffers at SSE
/// event boundaries because a placeholder split across two deltas matches in
/// neither one.
#[derive(Debug)]
pub struct RestoreWriter {
    masker: Masker,
    frame: Vec<u8>,
    closed: bool,
}

impl RestoreWriter {
    pub fn new(masker: Masker) -> Self {
        Self {
            masker,
            frame: Vec::new(),
            closed: false,
        }
    }

    /// Feed response bytes; returns the bytes safe to send now.
    pub fn write(&mut self, p: &[u8]) -> Vec<u8> {
        self.frame.extend_from_slice(p);
        let mut emitted = Vec::new();
        let mut out = std::mem::take(&mut self.frame);
        while let Some((event, rest)) = next_sse_event(&out) {
            emitted.extend(self.masker.unmask_bytes(&event));
            out = rest;
        }
        // Keep the part that is not a complete event, minus a tail that might be
        // the start of a placeholder.
        let held = hold_partial_placeholder(&out);
        if held > 0 && held < out.len() {
            let split = out.len() - held;
            emitted.extend(self.masker.unmask_bytes(&out[..split]));
            self.frame = out[split..].to_vec();
        } else if held == 0 && !out.is_empty() {
            emitted.extend(self.masker.unmask_bytes(&out));
        } else {
            self.frame = out;
        }
        emitted
    }

    /// Release whatever is held, restored, so the last tokens are not lost.
    pub fn close(&mut self) -> Vec<u8> {
        if self.closed {
            return Vec::new();
        }
        self.closed = true;
        let held = std::mem::take(&mut self.frame);
        self.masker.unmask_bytes(&held)
    }
}
