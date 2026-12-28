use serde_json::Value;
use std::collections::HashSet;

const DEDUP_KEY_CHARS: usize = 200;

pub(super) fn apply(body: &mut Value) -> bool {
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    let key = if object.contains_key("messages") {
        "messages"
    } else if object.contains_key("input") {
        "input"
    } else {
        return false;
    };
    let Some(items) = object.get_mut(key).and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for item in items.iter_mut() {
        if skips(item) {
            continue;
        }
        if let Some(text) = item
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned)
            && let Some(content) = item.get_mut("content")
        {
            let folded = fold(&text);
            if folded != text {
                *content = Value::String(folded);
                changed = true;
            }
        }
    }
    let mut seen = HashSet::new();
    items.retain(|item| {
        let role = item.get("role").and_then(Value::as_str).unwrap_or("");
        if matches!(role, "system" | "developer")
            && let Some(text) = item.get("content").and_then(Value::as_str)
        {
            let key = text
                .trim()
                .chars()
                .take(DEDUP_KEY_CHARS)
                .collect::<String>();
            if !seen.insert(key) {
                changed = true;
                return false;
            }
        }
        true
    });
    changed
}

fn skips(item: &Value) -> bool {
    matches!(
        item.get("role").and_then(Value::as_str),
        Some("tool" | "function")
    ) || item.get("type").and_then(Value::as_str) == Some("function_call_output")
}

fn fold(text: &str) -> String {
    if text.is_empty() {
        return text.to_owned();
    }
    let ends_newline = text.ends_with('\n');
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut output = String::with_capacity(text.len());
    let (mut in_fence, mut last_blank, mut first) = (false, false, true);
    for line in text.split('\n') {
        if in_fence {
            write_line(&mut output, line, &mut first);
            if is_fence(line) {
                in_fence = false;
                last_blank = false;
            }
            continue;
        }
        if is_fence(line) {
            write_line(&mut output, line, &mut first);
            in_fence = true;
            last_blank = false;
            continue;
        }
        let line = strip_trailing(line);
        if line.is_empty() || line == "\r" {
            if !last_blank {
                write_line(&mut output, "", &mut first);
                last_blank = true;
            }
        } else {
            write_line(&mut output, line, &mut first);
            last_blank = false;
        }
    }
    if ends_newline {
        output.push('\n');
    }
    output
}

fn write_line(output: &mut String, line: &str, first: &mut bool) {
    if !*first {
        output.push('\n');
    }
    *first = false;
    output.push_str(line);
}

fn is_fence(line: &str) -> bool {
    let line = line.trim_end_matches('\r');
    let indent = line
        .bytes()
        .take_while(|byte| *byte == b' ')
        .take(3)
        .count();
    let rest = &line[indent..];
    rest.starts_with("```") || rest.starts_with("~~~")
}

fn strip_trailing(line: &str) -> &str {
    let content_end = line.strip_suffix('\r').map_or(line.len(), str::len);
    let trimmed_end = line[..content_end].trim_end_matches([' ', '\t']).len();
    if content_end < line.len() {
        &line[..trimmed_end + 1]
    } else {
        &line[..trimmed_end]
    }
}
