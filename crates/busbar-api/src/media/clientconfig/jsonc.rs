//! Format-preserving JSONC editing: comments, key order and layout of the
//! user's file survive; only the spans an edit names change.

use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Object,
    Array,
    String,
    Scalar,
}

#[derive(Debug, Clone)]
pub(super) struct Node {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
    pub members: Vec<Member>,
}

#[derive(Debug, Clone)]
pub(super) struct Member {
    pub key: String,
    pub key_start: usize,
    pub value: Node,
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

type ParseResult<T> = Result<T, String>;

impl Parser<'_> {
    fn skip(&mut self) -> ParseResult<()> {
        loop {
            match self.bytes.get(self.pos) {
                Some(b' ' | b'\t' | b'\r' | b'\n') => self.pos += 1,
                Some(b'/') if self.bytes.get(self.pos + 1) == Some(&b'/') => {
                    while self.bytes.get(self.pos).is_some_and(|byte| *byte != b'\n') {
                        self.pos += 1;
                    }
                }
                Some(b'/') if self.bytes.get(self.pos + 1) == Some(&b'*') => {
                    let close = self.text[self.pos + 2..]
                        .find("*/")
                        .ok_or("unterminated block comment")?;
                    self.pos += close + 4;
                }
                _ => return Ok(()),
            }
        }
    }

    fn string(&mut self) -> ParseResult<(usize, usize, String)> {
        let start = self.pos;
        self.pos += 1;
        while let Some(byte) = self.bytes.get(self.pos) {
            match byte {
                b'\\' => self.pos += 2,
                b'"' => {
                    self.pos += 1;
                    let raw = &self.text[start..self.pos];
                    let value = serde_json::from_str::<String>(raw)
                        .map_err(|error| format!("invalid string: {error}"))?;
                    return Ok((start, self.pos, value));
                }
                _ => self.pos += 1,
            }
        }
        Err("unterminated string".into())
    }

    fn value(&mut self) -> ParseResult<Node> {
        self.skip()?;
        let start = self.pos;
        match self.bytes.get(self.pos) {
            None => Err("unexpected end of document".into()),
            Some(b'{') => {
                self.pos += 1;
                let mut members = Vec::new();
                loop {
                    self.skip()?;
                    match self.bytes.get(self.pos) {
                        Some(b'}') => {
                            self.pos += 1;
                            break;
                        }
                        Some(b',') => self.pos += 1,
                        Some(b'"') => {
                            let (key_start, _, key) = self.string()?;
                            self.skip()?;
                            if self.bytes.get(self.pos) != Some(&b':') {
                                return Err("expected ':' after object key".into());
                            }
                            self.pos += 1;
                            let value = self.value()?;
                            members.push(Member {
                                key,
                                key_start,
                                value,
                            });
                        }
                        _ => return Err("expected object key".into()),
                    }
                }
                Ok(Node {
                    kind: Kind::Object,
                    start,
                    end: self.pos,
                    members,
                })
            }
            Some(b'[') => {
                self.pos += 1;
                loop {
                    self.skip()?;
                    match self.bytes.get(self.pos) {
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        Some(b',') => self.pos += 1,
                        None => return Err("unterminated array".into()),
                        _ => {
                            self.value()?;
                        }
                    }
                }
                Ok(Node {
                    kind: Kind::Array,
                    start,
                    end: self.pos,
                    members: Vec::new(),
                })
            }
            Some(b'"') => {
                let (start, end, _) = self.string()?;
                Ok(Node {
                    kind: Kind::String,
                    start,
                    end,
                    members: Vec::new(),
                })
            }
            Some(_) => {
                while self
                    .bytes
                    .get(self.pos)
                    .is_some_and(|byte| !b" \t\r\n,]}/".contains(byte))
                {
                    self.pos += 1;
                }
                if self.pos == start {
                    return Err("unexpected character".into());
                }
                Ok(Node {
                    kind: Kind::Scalar,
                    start,
                    end: self.pos,
                    members: Vec::new(),
                })
            }
        }
    }
}

pub(super) fn parse(text: &str) -> ParseResult<Node> {
    let mut parser = Parser {
        text,
        bytes: text.as_bytes(),
        pos: 0,
    };
    let root = parser.value()?;
    parser.skip()?;
    if parser.pos != text.len() {
        return Err("trailing content after the document".into());
    }
    if root.kind != Kind::Object {
        return Err("config root must be an object".into());
    }
    Ok(root)
}

pub(super) fn find<'a>(root: &'a Node, path: &[&str]) -> Option<&'a Node> {
    let mut node = root;
    for key in path {
        if node.kind != Kind::Object {
            return None;
        }
        node = &node.members.iter().find(|member| member.key == *key)?.value;
    }
    Some(node)
}

/// Decoded string at `path`, when it is one.
pub(super) fn string_at(text: &str, root: &Node, path: &[&str]) -> Option<String> {
    let node = find(root, path)?;
    (node.kind == Kind::String)
        .then(|| serde_json::from_str(&text[node.start..node.end]).ok())
        .flatten()
}

pub(super) fn raw_at<'a>(text: &'a str, root: &Node, path: &[&str]) -> Option<&'a str> {
    let node = find(root, path)?;
    (!matches!(node.kind, Kind::Object | Kind::Array)).then(|| &text[node.start..node.end])
}

fn line_indent(text: &str, offset: usize) -> &str {
    let line_start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = text[line_start..]
        .find(|c: char| c != ' ' && c != '\t')
        .map_or(text.len(), |index| line_start + index);
    &text[line_start..end]
}

/// Compact JSON for a nested path ending in `value_json`.
fn nest(path: &[&str], value_json: &str) -> String {
    let mut out = String::new();
    for key in path {
        let _ = write!(
            out,
            "{{{}: ",
            serde_json::to_string(key).unwrap_or_default()
        );
    }
    out.push_str(value_json);
    out.push_str(&"}".repeat(path.len()));
    out
}

fn member_text(key: &str, value: &str) -> String {
    format!(
        "{}: {value}",
        serde_json::to_string(key).unwrap_or_default()
    )
}

/// Inserts `key: value` as the last member of `object`.
fn insert_member(text: &str, object: &Node, key: &str, value: &str) -> String {
    let entry = member_text(key, value);
    let mut out = String::with_capacity(text.len() + entry.len() + 8);
    if let Some(last) = object.members.last() {
        let before_key = &text[..last.key_start];
        let line_start = before_key.rfind('\n').map_or(0, |index| index + 1);
        let multiline = before_key[line_start..].trim().is_empty() && line_start > 0;
        let at = last.value.end;
        out.push_str(&text[..at]);
        if multiline {
            let _ = write!(out, ",\n{}{entry}", &text[line_start..last.key_start]);
        } else {
            let _ = write!(out, ", {entry}");
        }
        out.push_str(&text[at..]);
    } else {
        let indent = line_indent(text, object.start);
        let inner = format!("{indent}  ");
        out.push_str(&text[..object.start + 1]);
        let _ = write!(out, "\n{inner}{entry}\n{indent}");
        out.push_str(&text[object.end - 1..]);
    }
    out
}

/// Sets `path` to `value_json` (a JSON literal), creating missing objects.
pub(super) fn set(text: &str, path: &[&str], value_json: &str) -> ParseResult<String> {
    let root = parse(text)?;
    let mut object = &root;
    for (depth, key) in path.iter().enumerate() {
        let last = depth + 1 == path.len();
        match object.members.iter().find(|member| member.key == *key) {
            Some(member) if last => {
                let current = &text[member.value.start..member.value.end];
                if current == value_json {
                    return Ok(text.to_owned());
                }
                return Ok(format!(
                    "{}{value_json}{}",
                    &text[..member.value.start],
                    &text[member.value.end..]
                ));
            }
            Some(member) if member.value.kind == Kind::Object => object = &member.value,
            Some(_) => return Err(format!("{key}: not an object")),
            None => {
                let value = nest(&path[depth + 1..], value_json);
                return Ok(insert_member(text, object, key, &value));
            }
        }
    }
    Ok(text.to_owned())
}

/// Removes the member at `path`; a path that is not there is already deleted.
pub(super) fn delete(text: &str, path: &[&str]) -> ParseResult<String> {
    let root = parse(text)?;
    let mut object = &root;
    for (depth, key) in path.iter().enumerate() {
        let Some(index) = object.members.iter().position(|member| member.key == *key) else {
            return Ok(text.to_owned());
        };
        if depth + 1 != path.len() {
            if object.members[index].value.kind != Kind::Object {
                return Ok(text.to_owned());
            }
            object = &object.members[index].value;
            continue;
        }
        let member = &object.members[index];
        let (from, to) = if let Some(next) = object.members.get(index + 1) {
            (member.key_start, next.key_start)
        } else if index > 0 {
            let previous = &object.members[index - 1];
            let mut end = member.value.end;
            // A trailing comma after the removed member goes with it.
            let tail = &text[end..];
            let skipped = tail.len() - tail.trim_start().len();
            if tail.trim_start().starts_with(',') {
                end += skipped + 1;
            }
            (previous.value.end, end)
        } else {
            (object.start + 1, object.end - 1)
        };
        return Ok(format!("{}{}", &text[..from], &text[to..]));
    }
    Ok(text.to_owned())
}

pub(super) fn quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}
