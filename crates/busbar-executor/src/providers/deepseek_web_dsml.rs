//! DSML is the tool-call dialect the site models actually speak.
//!
//! ```text
//! <｜｜DSML｜｜ calls>
//! <｜｜DSML｜｜ invoke name="read">
//! <｜｜DSML｜｜ parameter name="path" string="true">https://wttr.in/Jakarta</｜｜DSML｜｜ parameter>
//! </｜｜DSML｜｜ invoke>
//! </｜｜DSML｜｜ calls>
//! ```
//!
//! Four spellings are in the wild and all of them are matched: the bar may be full-width (U+FF5C)
//! or ASCII, the marker may be padded with spaces, and a closing tag may or may not carry its
//! slash. A parser must key on what the model writes, not on how the notation reads when
//! described: closers matched against the slashless opener left every real block unparsed and
//! reached the client as literal markup.

use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use super::tools::{self as tools, ToolRequest, ToolSpec};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static DSML pattern")
}

static MARKER: LazyLock<Regex> = LazyLock::new(|| re(r"[｜|]{1,2}\s*DSML\s*[｜|]{1,2}"));
static INVOKE_OPEN: LazyLock<Regex> =
    LazyLock::new(|| re(r"<[｜|]{1,2}\s*DSML\s*[｜|]{1,2}\s*invoke(?-u:\b)"));
static PARAMETER_OPEN: LazyLock<Regex> =
    LazyLock::new(|| re(r"<[｜|]{1,2}\s*DSML\s*[｜|]{1,2}\s*parameter(?-u:\b)"));
static INVOKE_CLOSE: LazyLock<Regex> =
    LazyLock::new(|| re(r"</?[｜|]{1,2}\s*DSML\s*[｜|]{1,2}\s*invoke\s*>"));
static PARAMETER_CLOSE: LazyLock<Regex> =
    LazyLock::new(|| re(r"</?[｜|]{1,2}\s*DSML\s*[｜|]{1,2}\s*parameter\s*>"));
static ANY_OPEN: LazyLock<Regex> = LazyLock::new(|| re(r"<[｜|]{1,2}\s*DSML\s*[｜|]{1,2}"));
static ANY_CLOSE: LazyLock<Regex> = LazyLock::new(|| re(r"</[｜|]{1,2}\s*DSML\s*[｜|]{1,2}"));

pub fn has_dsml(text: &str) -> bool {
    MARKER.is_match(text)
}

/// Recovers every tool call written in DSML, not just the first: a model asked about two cities
/// writes two invokes in one answer. Only invokes naming a tool the client declared are
/// returned, and a repeated identical invoke runs once.
pub fn extract_dsml(text: &str, specs: &[ToolSpec], nonce: &str) -> Vec<ToolRequest> {
    let mut calls: Vec<ToolRequest> = Vec::new();
    for invoke in dsml_invokes(text) {
        let Some(call) = parse_dsml_invoke(&invoke, specs, nonce) else {
            continue;
        };
        if calls
            .iter()
            .any(|existing| existing.name == call.name && existing.arguments == call.arguments)
        {
            continue;
        }
        calls.push(call);
    }
    calls
}

/// Every invoke element in the answer, verbatim: the caller strips the call out of the answer to
/// recover whatever the model wrote around it, which only works if the removed text is exactly
/// what was there.
pub fn dsml_invokes(text: &str) -> Vec<String> {
    let mut invokes = Vec::new();
    let mut rest = text;
    loop {
        let Some(open) = INVOKE_OPEN.find(rest) else {
            return invokes;
        };
        rest = &rest[open.start()..];
        let Some(open_end) = rest.find('>') else {
            return invokes;
        };
        let head = &rest[..=open_end];
        rest = &rest[open_end + 1..];
        let Some(close) = INVOKE_CLOSE.find(rest) else {
            return invokes;
        };
        invokes.push(format!("{head}{}", &rest[..close.end()]));
        rest = &rest[close.end()..];
    }
}

/// Holds an invoke to the full contract: a `_nonce` parameter must match this request's, and its
/// arguments must validate against the declared schema.
fn parse_dsml_invoke(invoke: &str, specs: &[ToolSpec], nonce: &str) -> Option<ToolRequest> {
    let (attributes, body) = invoke.split_once('>')?;
    let name = dsml_attribute(attributes, "name");
    if name.is_empty() || !tools::tool_declared(&name, specs) {
        return None;
    }
    let params = dsml_parameters(body);
    let arguments = bound_arguments(&params, &name, specs, nonce)?;
    Some(ToolRequest {
        name,
        arguments,
        raw: invoke.to_owned(),
    })
}

/// `_nonce` is a binding parameter, not an argument: when the model emits one it must match the
/// request's and it never reaches the client. A missing binding is tolerated.
fn bound_arguments(
    params: &BTreeMap<String, String>,
    name: &str,
    specs: &[ToolSpec],
    nonce: &str,
) -> Option<String> {
    if let Some(bound) = params.get("_nonce").filter(|bound| !bound.is_empty())
        && (nonce.is_empty() || bound != nonce)
    {
        return None;
    }
    let trimmed: BTreeMap<String, String> = params
        .iter()
        .filter(|(key, _)| key.as_str() != "_nonce")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let arguments = arguments_from(&trimmed);
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&arguments) else {
        return None;
    };
    tools::validate_tool_arguments(specs, name, &object).then_some(arguments)
}

/// Properties are emitted sorted by name: the arguments string is compared when deciding whether
/// a call repeats, so the result must be byte-identical across identical turns.
fn arguments_from(params: &BTreeMap<String, String>) -> String {
    let mut out = String::from("{");
    for (index, (name, value)) in params.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&Value::String(name.clone()).to_string());
        out.push(':');
        // Every DSML value is a string; `string="true"` describes the body, not a JSON type.
        out.push_str(&Value::String(value.trim().to_owned()).to_string());
    }
    out.push('}');
    out
}

/// One quoted attribute value, matched only where it is a whole attribute so a `name=` nested in
/// a longer attribute name cannot be mistaken for it.
pub fn dsml_attribute(attributes: &str, key: &str) -> String {
    let marker = format!("{key}=");
    let mut rest = attributes;
    loop {
        let Some(at) = rest.find(&marker) else {
            return String::new();
        };
        let whole = at == 0 || matches!(rest.as_bytes()[at - 1], b' ' | b'\t' | b'\n' | b'\r');
        rest = &rest[at + marker.len()..];
        if !whole {
            continue;
        }
        let Some(quote) = rest.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
            return String::new();
        };
        let value = &rest[1..];
        return value
            .split_once(quote)
            .map(|(value, _)| value.to_owned())
            .unwrap_or_default();
    }
}

fn dsml_parameters(body: &str) -> BTreeMap<String, String> {
    let mut params = BTreeMap::new();
    let mut rest = body;
    loop {
        let Some(open) = PARAMETER_OPEN.find(rest) else {
            return params;
        };
        rest = &rest[open.end()..];
        let Some(open_end) = rest.find('>') else {
            return params;
        };
        let attributes = &rest[..open_end];
        rest = &rest[open_end + 1..];
        let Some(close) = PARAMETER_CLOSE.find(rest) else {
            return params;
        };
        let name = dsml_attribute(attributes, "name");
        if !name.is_empty() {
            params.insert(name, rest[..close.start()].to_owned());
        }
        rest = &rest[close.end()..];
    }
}

/// The tool names of an answer that was nothing but markup, so a transcript shows a call rather
/// than an empty assistant turn.
pub fn markup_call_summary(text: &str) -> String {
    let names: Vec<String> = dsml_invokes(text)
        .iter()
        .filter_map(|invoke| {
            let attributes = invoke.split('>').next().unwrap_or_default();
            let name = dsml_attribute(attributes, "name");
            (!name.is_empty()).then_some(name)
        })
        .collect();
    if names.is_empty() {
        String::new()
    } else {
        format!("[called {}]", names.join(", "))
    }
}

// ---- scrubber --------------------------------------------------------------------------

/// Strips DSML markup out of a character stream as it flows past, keeping only the prose around
/// it. The streaming executor feeds it each newly arrived tail of the answer; it consumes the
/// longest prefix whose content is decided and holds back anything that could still be part of an
/// unfinished tag or block.
#[derive(Default)]
pub struct Scrubber {
    /// Unclosed DSML elements while standing inside a block; positive means markup being dropped.
    depth: i64,
}

struct Tag {
    open_delta: i64,
    end: usize,
}

fn earliest(open: Option<regex::Match<'_>>, close: Option<regex::Match<'_>>) -> Option<usize> {
    match (open, close) {
        (Some(open), Some(close)) => Some(open.start().min(close.start())),
        (Some(open), None) => Some(open.start()),
        (None, Some(close)) => Some(close.start()),
        (None, None) => None,
    }
}

/// The next complete DSML tag, open or close; `None` when none exists or its `>` has not
/// arrived yet.
fn next_tag(text: &str) -> Option<Tag> {
    let start = earliest(ANY_OPEN.find(text), ANY_CLOSE.find(text))?;
    let tag_end = text[start..].find('>')?;
    let open_delta = if text.as_bytes().get(start + 1) == Some(&b'/') {
        -1
    } else {
        1
    };
    Some(Tag {
        open_delta,
        end: start + tag_end + 1,
    })
}

impl Scrubber {
    /// Consumes as much of `tail` as is decidable; returns the clean text and the bytes consumed.
    pub fn scrub(&mut self, tail: &str) -> (String, usize) {
        let mut out = String::new();
        let mut off = 0;
        while off < tail.len() {
            let rest = &tail[off..];
            if self.depth > 0 {
                let Some(tag) = next_tag(rest) else {
                    return (out, off);
                };
                off += tag.end;
                self.depth = (self.depth + tag.open_delta).max(0);
                continue;
            }
            let Some(at) = earliest(ANY_OPEN.find(rest), ANY_CLOSE.find(rest)) else {
                // A tail ending mid-tag (a lone `<`, `<｜`) is held back, or the first bytes of
                // the markup leak as text while the rest is skipped.
                if let Some(cut) = tag_prefix_cut(rest) {
                    return (out, off + cut);
                }
                out.push_str(rest);
                return (out, tail.len());
            };
            out.push_str(&rest[..at]);
            off += at;
            let Some(tag) = next_tag(&tail[off..]) else {
                // The tag is not complete yet; hold from its start.
                return (out, off);
            };
            if tag.open_delta > 0 {
                self.depth = 1;
            }
            off += tag.end;
        }
        (out, off)
    }
}

const FULLWIDTH_BAR: &str = "\u{FF5C}";

fn take_bars(mut rest: &str) -> (&str, usize) {
    let mut bars = 0;
    while bars < 2 {
        if let Some(next) = rest.strip_prefix('|') {
            rest = next;
        } else if let Some(next) = rest.strip_prefix(FULLWIDTH_BAR) {
            rest = next;
        } else {
            break;
        }
        bars += 1;
    }
    (rest, bars)
}

fn trim_space(mut text: &str, max: usize) -> &str {
    let mut n = 0;
    while n < max && text.starts_with([' ', '\t', '\n', '\r']) {
        text = &text[1..];
        n += 1;
    }
    text
}

/// Whether `s` is a prefix of a DSML tag opening or closing pattern: a lone `<`, or `<` followed
/// by up to two bars and whitespace.
fn is_tag_prefix(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('<') else {
        return false;
    };
    let (rest, bars) = take_bars(rest);
    if bars == 0 && !rest.is_empty() {
        return false;
    }
    let rest = trim_space(rest, 4);
    const DSML: &str = "DSML";
    let n = rest.len().min(DSML.len());
    if n > 0 && !rest.is_char_boundary(n) {
        return false;
    }
    if n > 0 && rest[..n] != DSML[..n] {
        return false;
    }
    let rest = &rest[n..];
    if n < DSML.len() {
        return true;
    }
    let rest = trim_space(rest, 4);
    let (rest, _) = take_bars(rest);
    rest.is_empty()
}

/// The offset of the last `<` that starts a yet-incomplete DSML tag. Only a trailing partial tag
/// is held; a `<` already decided to be prose is emitted.
fn tag_prefix_cut(s: &str) -> Option<usize> {
    s.char_indices()
        .rev()
        .filter(|(_, c)| *c == '<')
        .map(|(index, _)| index)
        .find(|index| is_tag_prefix(&s[*index..]))
}

/// Removes every DSML element from an answer: tags, parameter bodies, stray closers; prose
/// survives. A block never closed runs to the end of the answer (the model was cut off mid-call).
pub fn strip_dsml(text: &str) -> String {
    if !has_dsml(text) {
        return text.to_owned();
    }
    let mut scrubber = Scrubber::default();
    let (clean, _) = scrubber.scrub(text);
    clean.trim().to_owned()
}

