//! Repair of tool-call argument JSON that was cut off mid-stream.

use serde::de::IgnoredAny;
use serde_json::Value;

/// True when `s` is one complete JSON document.
pub fn is_valid_json(s: &str) -> bool {
    serde_json::from_str::<IgnoredAny>(s).is_ok()
}

/// Closes open string literals, brackets and braces of JSON that upstream cut
/// off (max_tokens, dropped stream). Valid input is returned trimmed; input
/// that cannot be repaired is returned as given (trimmed).
pub fn repair_truncated_json(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return "{}".to_owned();
    }
    if is_valid_json(s) {
        return s.to_owned();
    }

    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut escape = false;
    for c in s.chars() {
        if in_string {
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '}' | ']' if stack.last() == Some(&c) => {
                stack.pop();
            }
            _ => {}
        }
    }

    let mut res = s.to_owned();
    if in_string {
        if escape {
            res.pop();
        }
        res.push('"');
    }

    let trimmed = res.trim_end_matches([' ', '\t', '\r', '\n']);
    if trimmed.ends_with(':') {
        res = format!("{trimmed}\"\"");
    } else if trimmed.ends_with(',') {
        res = trimmed.trim_end_matches(',').to_owned();
    }
    res.extend(stack.iter().rev());

    if is_valid_json(&res) {
        res
    } else {
        s.to_owned()
    }
}

/// Parses tool-call arguments into a JSON value that is always safe to embed
/// in a Claude `tool_use.input`: repaired when truncated, `{"raw": ...}` when
/// hopeless, `{}` when empty.
pub fn safe_tool_call_input(raw: &str) -> Value {
    let raw = raw.trim();
    if raw.is_empty() {
        return Value::Object(Default::default());
    }
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        return v;
    }
    if let Ok(v) = serde_json::from_str::<Value>(&repair_truncated_json(raw)) {
        return v;
    }
    serde_json::json!({ "raw": raw })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs() {
        let cases = [
            ("", "{}"),
            (r#"{"a":1}"#, r#"{"a":1}"#),
            (r#"{"a":"b"#, r#"{"a":"b"}"#),
            (r#"{"a":"b\"#, r#"{"a":"b"}"#),
            (r#"{"a":"#, r#"{"a":""}"#),
            (r#"{"a":1,"#, r#"{"a":1}"#),
            (r#"{"a":[1,2"#, r#"{"a":[1,2]}"#),
            (r#"{"a":{"b":"c"#, r#"{"a":{"b":"c"}}"#),
        ];
        for (input, want) in cases {
            assert_eq!(repair_truncated_json(input), want, "{input}");
        }
    }

    #[test]
    fn unrepairable_is_returned_as_is() {
        assert_eq!(repair_truncated_json("not json"), "not json");
    }

    #[test]
    fn safe_input_falls_back() {
        assert_eq!(safe_tool_call_input(""), serde_json::json!({}));
        assert_eq!(
            safe_tool_call_input(r#"{"a":"b"#),
            serde_json::json!({"a": "b"})
        );
        assert_eq!(
            safe_tool_call_input("nope"),
            serde_json::json!({"raw": "nope"})
        );
    }
}
