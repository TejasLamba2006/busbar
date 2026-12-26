//! DeepSeek DSML tool-invocation markup: parsing, stripping and the
//! split-tag probe the stream translator uses.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;

// RE2 `\s` and `\b` are ASCII-only; the explicit class and `(?-u:\b)` keep that.
const BAR: &str = "[｜|‖]{1,2}";
const WS: &str = "[\\t\\n\\f\\r ]*";

fn re(pattern: String) -> Regex {
    // The patterns are literals assembled from constants above.
    Regex::new(&pattern).unwrap_or_else(|e| panic!("static DSML regex: {e}"))
}

static MARKER: LazyLock<Regex> = LazyLock::new(|| re(format!("{BAR}{WS}DSML{WS}{BAR}")));
static INVOKE_OPEN: LazyLock<Regex> =
    LazyLock::new(|| re(format!("<{BAR}{WS}DSML{WS}{BAR}{WS}invoke(?-u:\\b)")));
static INVOKE_CLOSE: LazyLock<Regex> =
    LazyLock::new(|| re(format!("</?{BAR}{WS}DSML{WS}{BAR}{WS}invoke{WS}>")));
static PARAMETER_OPEN: LazyLock<Regex> =
    LazyLock::new(|| re(format!("<{BAR}{WS}DSML{WS}{BAR}{WS}parameter(?-u:\\b)")));
static PARAMETER_CLOSE: LazyLock<Regex> =
    LazyLock::new(|| re(format!("</?{BAR}{WS}DSML{WS}{BAR}{WS}parameter{WS}>")));
static ANY_OPEN: LazyLock<Regex> = LazyLock::new(|| re(format!("<{BAR}{WS}DSML{WS}{BAR}")));
static ANY_CLOSE: LazyLock<Regex> = LazyLock::new(|| re(format!("</{BAR}{WS}DSML{WS}{BAR}")));

/// One parsed DSML tool invocation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DsmlToolRequest {
    /// Always empty from the parser; callers mint ids.
    pub id: String,
    pub name: String,
    /// JSON object text, keys sorted, values as strings.
    pub arguments: String,
}

/// Byte range of the first DSML open tag prefix (`<|DSML|`) in `text`.
pub fn find_dsml_open(text: &str) -> Option<(usize, usize)> {
    ANY_OPEN.find(text).map(|m| (m.start(), m.end()))
}

/// Parses every DSML invoke out of `text` and returns the surrounding prose
/// (all DSML markup removed) plus the calls. A non-empty `tool_names` keeps
/// only invokes naming a declared tool.
pub fn extract_dsml_tool_calls(
    text: &str,
    tool_names: &[String],
) -> (String, Vec<DsmlToolRequest>) {
    let invokes = dsml_invokes(text);
    if invokes.is_empty() {
        return (strip_dsml(text), Vec::new());
    }
    let calls = invokes
        .iter()
        .filter_map(|invoke| parse_invoke(invoke))
        .filter(|call| tool_names.is_empty() || tool_names.contains(&call.name))
        .collect();
    (strip_dsml(text), calls)
}

fn dsml_invokes(text: &str) -> Vec<String> {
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

fn parse_invoke(invoke: &str) -> Option<DsmlToolRequest> {
    let (attributes, body) = invoke.split_once('>')?;
    let name = attribute(attributes, "name");
    if name.is_empty() {
        return None;
    }
    Some(DsmlToolRequest {
        id: String::new(),
        name: name.to_owned(),
        arguments: arguments(body),
    })
}

/// Reads one quoted attribute value, matched as a whole attribute.
fn attribute<'a>(attributes: &'a str, key: &str) -> &'a str {
    let marker = format!("{key}=");
    let mut rest = attributes;
    loop {
        let Some(at) = rest.find(&marker) else {
            return "";
        };
        let whole = at == 0 || matches!(rest.as_bytes()[at - 1], b' ' | b'\t' | b'\n' | b'\r');
        rest = &rest[at + marker.len()..];
        if !whole {
            continue;
        }
        let Some(quote) = rest.chars().next() else {
            return "";
        };
        if quote != '"' && quote != '\'' {
            return "";
        }
        return rest[1..].split_once(quote).map_or("", |(value, _)| value);
    }
}

/// Builds the JSON arguments object from parameter elements, sorted by name
/// for byte-identical output across identical turns.
fn arguments(body: &str) -> String {
    let params = parameters(body);
    let mut out = String::from("{");
    for (i, (name, value)) in params.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&json_quote(name));
        out.push(':');
        out.push_str(&json_quote(value.trim()));
    }
    out.push('}');
    out
}

fn parameters(body: &str) -> BTreeMap<String, &str> {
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
        let name = attribute(attributes, "name");
        if !name.is_empty() {
            params.insert(name.to_owned(), &rest[..close.start()]);
        }
        rest = &rest[close.end()..];
    }
}

fn json_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned())
}

/// Removes every DSML element from an answer so no markup reaches the user.
pub fn strip_dsml(text: &str) -> String {
    if !MARKER.is_match(text) {
        return text.to_owned();
    }
    let mut scrubber = Scrubber { depth: 0 };
    let (clean, _) = scrubber.scrub(text);
    clean.trim().to_owned()
}

/// Strips DSML markup out of a character stream, keeping only the prose.
struct Scrubber {
    depth: i32,
}

struct Tag {
    open_delta: i32,
    end: usize,
}

impl Scrubber {
    /// Consumes as much of `tail` as is decidable; returns the clean text and
    /// the number of bytes consumed.
    fn scrub(&mut self, tail: &str) -> (String, usize) {
        let mut out = String::new();
        let mut off = 0;
        while off < tail.len() {
            let view = &tail[off..];
            if self.depth > 0 {
                let Some(tag) = next_tag(view) else {
                    return (out, off);
                };
                off += tag.end;
                self.depth = (self.depth + tag.open_delta).max(0);
                continue;
            }
            let at = match (ANY_OPEN.find(view), ANY_CLOSE.find(view)) {
                (Some(o), Some(c)) => o.start().min(c.start()),
                (Some(o), None) => o.start(),
                (None, Some(c)) => c.start(),
                (None, None) => {
                    if let Some(cut) = tag_prefix_cut(view) {
                        out.push_str(&view[..cut]);
                        return (out, off + cut);
                    }
                    out.push_str(view);
                    return (out, tail.len());
                }
            };
            out.push_str(&view[..at]);
            off += at;
            let Some(tag) = next_tag(&tail[off..]) else {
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

/// Finds the next complete DSML tag, open or close.
fn next_tag(text: &str) -> Option<Tag> {
    let start = match (ANY_OPEN.find(text), ANY_CLOSE.find(text)) {
        (Some(o), Some(c)) => o.start().min(c.start()),
        (Some(o), None) => o.start(),
        (None, Some(c)) => c.start(),
        (None, None) => return None,
    };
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

fn tag_prefix_cut(s: &str) -> Option<usize> {
    s.char_indices()
        .rev()
        .find(|&(i, c)| c == '<' && is_tag_prefix(&s[i..]))
        .map(|(i, _)| i)
}

fn eat_bars(mut rest: &str) -> (&str, usize) {
    let mut n = 0;
    while n < 2 {
        let Some(r) = rest.strip_prefix('|').or_else(|| rest.strip_prefix('｜')) else {
            break;
        };
        rest = r;
        n += 1;
    }
    (rest, n)
}

fn trim_ws(s: &str, max: usize) -> &str {
    let n = s
        .bytes()
        .take(max)
        .take_while(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        .count();
    &s[n..]
}

/// True when `s` could still grow into a DSML open/close tag (`<`, `<|`,
/// `<|DS`, `<|DSML`, `<|DSML|`, ...): the stream must hold it back.
pub fn is_tag_prefix(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('<') else {
        return false;
    };
    let (rest, bars) = eat_bars(rest);
    if bars == 0 && !rest.is_empty() {
        return false;
    }
    let rest = trim_ws(rest, 4);
    const DSML: &str = "DSML";
    let n = rest.len().min(DSML.len());
    if n > 0 && (!rest.is_char_boundary(n) || rest[..n] != DSML[..n]) {
        return false;
    }
    if n < DSML.len() {
        return true;
    }
    eat_bars(trim_ws(&rest[n..], 4)).0.is_empty()
}

/// Splits `buf` into (text safe to stream, tail to hold back): a trailing `<`
/// that may open a DSML tag is undecidable until the next chunk arrives.
pub fn dsml_stream_split(buf: &str) -> (&str, &str) {
    match buf.rfind('<') {
        Some(lt) if is_tag_prefix(&buf[lt..]) => (&buf[..lt], &buf[lt..]),
        _ => (buf, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "Sure.<｜DSML｜function_calls><｜DSML｜invoke name=\"Read\"><｜DSML｜parameter name=\"file_path\" string=\"true\">/tmp/x</｜DSML｜parameter></｜DSML｜invoke></｜DSML｜function_calls>";

    #[test]
    fn extracts_and_strips() {
        let (prose, calls) = extract_dsml_tool_calls(SAMPLE, &[]);
        assert_eq!(prose, "Sure.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "Read");
        assert_eq!(calls[0].arguments, r#"{"file_path":"/tmp/x"}"#);
    }

    #[test]
    fn filters_undeclared_tools() {
        let (prose, calls) = extract_dsml_tool_calls(SAMPLE, &["Other".to_owned()]);
        assert_eq!(prose, "Sure.");
        assert!(calls.is_empty());
    }

    #[test]
    fn parameters_sorted_by_name() {
        let text = "<|DSML|invoke name=\"t\"><|DSML|parameter name=\"b\">2</|DSML|parameter><|DSML|parameter name=\"a\">1</|DSML|parameter></|DSML|invoke>";
        let (_, calls) = extract_dsml_tool_calls(text, &[]);
        assert_eq!(calls[0].arguments, r#"{"a":"1","b":"2"}"#);
    }

    #[test]
    fn plain_text_untouched() {
        assert_eq!(strip_dsml("hello <b>world</b>"), "hello <b>world</b>");
    }

    #[test]
    fn stream_split_holds_possible_tag() {
        assert_eq!(dsml_stream_split("hello <"), ("hello ", "<"));
        assert_eq!(dsml_stream_split("hello <|DS"), ("hello ", "<|DS"));
        assert_eq!(dsml_stream_split("a < b"), ("a < b", ""));
        assert_eq!(dsml_stream_split("no tag"), ("no tag", ""));
        assert_eq!(dsml_stream_split("x <｜｜DSML｜"), ("x ", "<｜｜DSML｜"));
    }

    #[test]
    fn attribute_requires_whole_name() {
        assert_eq!(attribute(" rename=\"x\" name=\"y\"", "name"), "y");
        assert_eq!(attribute(" name='z'", "name"), "z");
        assert_eq!(attribute(" name=z", "name"), "");
    }
}
