//! Request-gated removal of valid JSON Markdown fences.
use serde_json::{Value, json};

/// Report whether request requested JSON-object or JSON-schema output.
pub fn wants_json(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    match value.get("response_format") {
        Some(Value::String(s)) => s.contains("json"),
        Some(Value::Object(format)) => matches!(
            format.get("type").and_then(Value::as_str),
            Some("json_object" | "json_schema")
        ),
        _ => false,
    }
}

/// Strip a surrounding Markdown fence only when contents form valid JSON.
pub fn strip_json_fence(body: &[u8]) -> Vec<u8> {
    if body.is_empty() {
        return body.to_vec();
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return body.to_vec();
    };
    let text = text.trim();
    let ticks = text.bytes().take_while(|byte| *byte == b'`').count();
    if ticks < 3 {
        return body.to_vec();
    }
    let Some(open_end) = text.find('\n') else {
        return body.to_vec();
    };
    let rest = &text[open_end + 1..];
    let tail = rest.trim_end_matches(['\r', '\n', ' ', '\t']);
    let (close_start, close_len) = last_fence(tail, ticks);
    if close_start == usize::MAX || !tail[close_start + close_len..].trim().is_empty() {
        return body.to_vec();
    }
    let inner = rest[..close_start].trim();
    if inner.is_empty() || serde_json::from_str::<Value>(inner).is_err() {
        return body.to_vec();
    }
    inner.as_bytes().to_vec()
}

fn last_fence(text: &str, min_len: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut last = (usize::MAX, 0);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i] == b'`' {
            i += 1;
        }
        if i - start >= min_len {
            last = (start, i - start);
        }
    }
    last
}

/// Strip a fenced JSON answer only when request explicitly asked for JSON output.
pub fn apply_json_fence(request: &[u8], response: &[u8]) -> Vec<u8> {
    if wants_json(request) {
        strip_json_fence(response)
    } else {
        response.to_vec()
    }
}

/// Strip valid fenced JSON in every string message.content and preserve other fields.
pub fn apply_contents(request: &[u8], response: &[u8]) -> Vec<u8> {
    if !wants_json(request) {
        return response.to_vec();
    }
    let stripped = strip_json_fence(response);
    let Ok(mut body) = serde_json::from_slice::<Value>(&stripped) else {
        return stripped;
    };
    let Some(choices) = body.get_mut("choices").and_then(Value::as_array_mut) else {
        return stripped;
    };
    let mut changed = false;
    for choice in choices {
        let Some(content) = choice.pointer_mut("/message/content") else {
            continue;
        };
        let Some(text) = content.as_str() else {
            continue;
        };
        let new = strip_json_fence(text.as_bytes());
        if new != text.as_bytes() {
            *content = json!(String::from_utf8_lossy(&new));
            changed = true;
        }
    }
    if changed {
        serde_json::to_vec(&body).unwrap_or(stripped)
    } else {
        stripped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wants_understands_response_format_shapes() {
        for body in [
            br#"{"response_format":"json_object"}"#.as_slice(),
            br#"{"response_format":{"type":"json_schema"}}"#,
        ] {
            assert!(wants_json(body));
        }
        for body in [
            br#"{"response_format":"text"}"#.as_slice(),
            br#"{"response_format":null}"#,
        ] {
            assert!(!wants_json(body));
        }
    }
    #[test]
    fn preserves_opening_delimiter_width_and_closing_minimum() {
        let body = b"````json\n{\"snippet\":\"```\\ncode\\n```\"}\n````";
        assert_eq!(strip_json_fence(body), br#"{"snippet":"```\ncode\n```"}"#);
        let short_close = b"````json\n{\"a\":1}\n```";
        assert_eq!(strip_json_fence(short_close), short_close);
    }

    #[test]
    fn strip_requires_closed_valid_fence() {
        assert_eq!(strip_json_fence(b"```json\n{\"a\":1}\n```"), br#"{"a":1}"#);
        assert_eq!(
            strip_json_fence(b"````json\n{\"a\":1}\n````"),
            br#"{"a":1}"#
        );
        for body in [
            b"```json\nnot json\n```".as_slice(),
            b"```json\n{\"a\":1}",
            b"prose\n```json\n{}\n```",
        ] {
            assert_eq!(strip_json_fence(body), body);
        }
    }
    #[test]
    fn request_gate_and_contents_preserve_envelope() {
        let request = br#"{"response_format":{"type":"json_object"}}"#;
        assert_eq!(
            apply_json_fence(br#"{}"#, b"```json\n{}\n```"),
            b"```json\n{}\n```"
        );
        let response =
            br#"{"id":"x","choices":[{"message":{"content":"```json\n{\"a\":1}\n```"}}]}"#;
        let out: Value = serde_json::from_slice(&apply_contents(request, response)).unwrap();
        assert_eq!(out["id"], "x");
        assert_eq!(out["choices"][0]["message"]["content"], r#"{"a":1}"#);
    }

    #[test]
    fn wants_matches_go_response_format_matrix() {
        for (body, want) in [
            (r#"{"response_format":{"type":"json_object"}}"#, true),
            (
                r#"{"response_format":{"type":"json_schema","json_schema":{}}}"#,
                true,
            ),
            (r#"{"response_format":"json_object"}"#, true),
            (r#"{"response_format":"json_schema"}"#, true),
            (r#"{"response_format":"vendor-json-mode"}"#, true),
            (r#"{"response_format":{"type":"text"}}"#, false),
            (r#"{"response_format":"text"}"#, false),
            (r#"{"messages":[]}"#, false),
            (r#"{"response_format":null}"#, false),
            (r#"{"response_format":""}"#, false),
            (r#"{"response_format":{}}"#, false),
            (r#"{"response_format":{"type":}"#, false),
            (r#"{"response_format":"yaml"}"#, false),
            (r#"{"response_format":[]}"#, false),
            ("not json", false),
        ] {
            assert_eq!(wants_json(body.as_bytes()), want, "{body}");
        }
    }

    #[test]
    fn strip_matches_go_fence_matrix() {
        for (body, want) in [
            (
                "```json\n{\"city\":\"Bandung\"}\n```",
                r#"{"city":"Bandung"}"#,
            ),
            ("```json\n[1,2,3]\n```", "[1,2,3]"),
            ("```\n{\"a\":1}\n```", r#"{"a":1}"#),
            ("```JSON\n{\"a\":1}\n```", r#"{"a":1}"#),
            ("\n\n```json\n{\"a\":1}\n```\n\n", r#"{"a":1}"#),
            (
                "```json\n{\"snippet\":\"```\\ncode\\n```\"}\n```",
                r#"{"snippet":"```\ncode\n```"}"#,
            ),
            (
                "Here is the answer:\n```json\n{\"a\":1}\n```",
                "Here is the answer:\n```json\n{\"a\":1}\n```",
            ),
            ("```json\n{\"a\":1}", "```json\n{\"a\":1}"),
            ("```json\n```", "```json\n```"),
            (
                "```json\nnot json at all\n```",
                "```json\nnot json at all\n```",
            ),
            (r#"{"a":1}"#, r#"{"a":1}"#),
            (
                "```json\n{\"a\":1}\n```\nHope that helps",
                "```json\n{\"a\":1}\n```\nHope that helps",
            ),
            ("````json\n{\"a\":1}\n````", r#"{"a":1}"#),
            ("`````json\n{\"a\":1}\n`````", r#"{"a":1}"#),
            (
                "````json\n{\"snippet\":\"```\\ncode\\n```\"}\n````",
                r#"{"snippet":"```\ncode\n```"}"#,
            ),
            (
                "````json\n{\"a\":1}\n````\nHope that helps",
                "````json\n{\"a\":1}\n````\nHope that helps",
            ),
            ("````json\n{\"a\":1}", "````json\n{\"a\":1}"),
            ("``json\n{\"a\":1}\n``", "``json\n{\"a\":1}\n``"),
        ] {
            assert_eq!(strip_json_fence(body.as_bytes()), want.as_bytes(), "{body}");
        }
    }

    #[test]
    fn apply_contents_matches_go_chat_envelope_cases() {
        let request = br#"{"response_format":"json_object"}"#;
        let fence = |json: &str| format!("```json\n{json}\n```");
        let wrap = |content: &str| {
            serde_json::json!({"choices":[{"message":{"content":content}}]}).to_string()
        };
        let cases = [
            (
                wrap(&fence(r#"{"city":"Bandung"}"#)),
                Some(r#"{"city":"Bandung"}"#),
            ),
            (
                wrap(&format!("Here is the answer:\n{}", fence(r#"{"a":1}"#))),
                Some("Here is the answer:\n```json\n{\"a\":1}\n```"),
            ),
            (wrap(&fence("not json")), Some("```json\nnot json\n```")),
            (wrap(r#"{"a":1}"#), Some(r#"{"a":1}"#)),
        ];
        for (body, expected) in cases {
            let result = apply_contents(request, body.as_bytes());
            let parsed: Value = serde_json::from_slice(&result).unwrap();
            let content = parsed
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str);
            assert_eq!(content, expected, "{body}");
        }
        let non_chat = br#"{"result":"```json\n{\"a\":1}\n```"}"#;
        assert_eq!(apply_contents(request, non_chat), non_chat);

        let all = serde_json::json!({"choices":[
            {"message":{"content":fence(r#"{"a":1}"#)}},
            {"message":{"content":fence(r#"{"b":2}"#)}}
        ]})
        .to_string();
        let out: Value = serde_json::from_slice(&apply_contents(request, all.as_bytes())).unwrap();
        assert_eq!(out["choices"][0]["message"]["content"], r#"{"a":1}"#);
        assert_eq!(out["choices"][1]["message"]["content"], r#"{"b":2}"#);

        let whole = fence(r#"{"a":1}"#);
        assert_eq!(apply_contents(request, whole.as_bytes()), br#"{"a":1}"#);
        let enveloped = wrap(&fence(r#"{"a":1}"#));
        assert_eq!(
            apply_contents(br#"{"response_format":"text"}"#, enveloped.as_bytes()),
            enveloped.as_bytes()
        );
        assert_eq!(
            apply_contents(request, b"not a chat response"),
            b"not a chat response"
        );
    }

    #[test]
    fn strip_does_not_mutate_input_and_gate_preserves_unrequested_bytes() {
        let body = b"```json\n{\"a\":1}\n```";
        let before = body.to_vec();
        let _ = strip_json_fence(body);
        assert_eq!(body.as_slice(), before.as_slice());
        assert_eq!(apply_json_fence(br#"{}"#, body), body);
        assert_eq!(
            apply_json_fence(br#"{"response_format":"json_object"}"#, body),
            br#"{"a":1}"#
        );
        assert!(apply_json_fence(br#"{"response_format":"json_object"}"#, b"").is_empty());
    }
}
