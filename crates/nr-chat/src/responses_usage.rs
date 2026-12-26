//! Go `SanitizeResponsesNullUsage`: token counters of a Responses `usage` object are never
//! emitted as JSON `null`, so typed clients (Codex CLI, typed SDKs) can deserialize them.

use std::borrow::Cow;

use axum::{body::Body, http::header, response::Response};
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{Map, Value};

const TOKEN_FIELDS: [&str; 8] = [
    "total_tokens",
    "input_tokens",
    "output_tokens",
    "prompt_tokens",
    "completion_tokens",
    "cached_tokens",
    "cache_read_input_tokens",
    "reasoning_tokens",
];

const DETAIL_KEYS: [&str; 4] = [
    "input_tokens_details",
    "output_tokens_details",
    "prompt_tokens_details",
    "completion_tokens_details",
];

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn zero_nulls(map: &mut Map<String, Value>, wanted: impl Fn(&str) -> bool) -> bool {
    let mut changed = false;
    for (key, value) in map.iter_mut() {
        if value.is_null() && wanted(key) {
            *value = Value::from(0);
            changed = true;
        }
    }
    changed
}

fn sanitize_usage_object(usage: &mut Map<String, Value>) -> bool {
    let mut changed = zero_nulls(usage, |key| {
        TOKEN_FIELDS.contains(&key) || key.ends_with("_tokens")
    });
    for key in DETAIL_KEYS {
        if let Some(Value::Object(details)) = usage.get_mut(key) {
            changed |= zero_nulls(details, |name| {
                name.ends_with("_tokens") || name == "cache_read_input_tokens"
            });
        }
    }
    changed
}

/// Top-level `usage` and the nested `response.usage` of one JSON document.
fn sanitize_json(raw: &[u8]) -> Option<Vec<u8>> {
    let Ok(Value::Object(mut root)) = serde_json::from_slice::<Value>(raw) else {
        return None;
    };
    let mut changed = false;
    if let Some(Value::Object(usage)) = root.get_mut("usage") {
        changed |= sanitize_usage_object(usage);
    }
    if let Some(Value::Object(usage)) = root
        .get_mut("response")
        .and_then(Value::as_object_mut)
        .and_then(|response| response.get_mut("usage"))
    {
        changed |= sanitize_usage_object(usage);
    }
    if !changed {
        return None;
    }
    serde_json::to_vec(&Value::Object(root)).ok()
}

fn sanitize_sse(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    let mut changed = false;
    for line in data.split_inclusive(|byte| *byte == b'\n') {
        let trimmed = line.trim_ascii_start();
        if let Some(payload) = trimmed.strip_prefix(b"data:") {
            let payload = payload.trim_ascii();
            if payload.first() == Some(&b'{')
                && contains(payload, br#""usage""#)
                && contains(payload, b"null")
                && let Some(sanitized) = sanitize_json(payload)
            {
                changed = true;
                out.extend_from_slice(b"data: ");
                out.extend_from_slice(&sanitized);
                out.extend_from_slice(if line.ends_with(b"\r\n") { b"\r\n" } else { b"\n" });
                continue;
            }
        }
        out.extend_from_slice(line);
    }
    changed.then_some(out)
}

/// A payload that is one SSE chunk or one JSON object; anything else passes untouched.
pub fn sanitize_null_usage(payload: &[u8]) -> Cow<'_, [u8]> {
    if payload.is_empty() || !contains(payload, br#""usage""#) || !contains(payload, b"null") {
        return Cow::Borrowed(payload);
    }
    let sanitized = if contains(payload, b"data:") {
        sanitize_sse(payload)
    } else {
        let trimmed = payload.trim_ascii();
        (trimmed.first() == Some(&b'{') && trimmed.last() == Some(&b'}'))
            .then(|| sanitize_json(payload))
            .flatten()
    };
    sanitized.map_or(Cow::Borrowed(payload), Cow::Owned)
}

/// Runs a `/responses` reply through `sanitize_null_usage`. A stream is cut at line ends so a
/// frame split over two network chunks is still seen whole; a JSON body is read once.
pub async fn sanitize_response(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if content_type.starts_with("text/event-stream") {
        let mut upstream = body.into_data_stream();
        let stream = async_stream::stream! {
            let mut pending: Vec<u8> = Vec::new();
            while let Some(chunk) = upstream.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        yield Err(error);
                        return;
                    }
                };
                pending.extend_from_slice(&chunk);
                let Some(end) = pending.iter().rposition(|byte| *byte == b'\n') else {
                    continue;
                };
                let rest = pending.split_off(end + 1);
                let ready = std::mem::replace(&mut pending, rest);
                let sanitized = match sanitize_null_usage(&ready) {
                    Cow::Owned(sanitized) => Some(sanitized),
                    Cow::Borrowed(_) => None,
                };
                yield Ok::<Bytes, axum::Error>(Bytes::from(sanitized.unwrap_or(ready)));
            }
            if !pending.is_empty() {
                yield Ok(Bytes::from(sanitize_null_usage(&pending).into_owned()));
            }
        };
        return Response::from_parts(parts, Body::from_stream(stream));
    }
    if !content_type.starts_with("application/json") {
        return Response::from_parts(parts, body);
    }
    match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => {
            let sanitized = match sanitize_null_usage(&bytes) {
                Cow::Owned(sanitized) => Some(sanitized),
                Cow::Borrowed(_) => None,
            };
            match sanitized {
                Some(sanitized) => {
                    parts.headers.remove(header::CONTENT_LENGTH);
                    Response::from_parts(parts, Body::from(sanitized))
                }
                None => Response::from_parts(parts, Body::from(bytes)),
            }
        }
        Err(error) => crate::service::error_response(
            axum::http::StatusCode::BAD_GATEWAY,
            &format!("reading the upstream reply failed: {error}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload(bytes: &[u8]) -> Value {
        let text = String::from_utf8_lossy(bytes);
        let json = text
            .lines()
            .find_map(|line| line.trim_start().strip_prefix("data:"))
            .unwrap_or(&text);
        serde_json::from_str(json.trim()).expect("sanitized JSON")
    }

    // go: internal/handlers/chat/responses_test.go::TestResponses_SanitizeNullUsage_TableDriven
    #[test]
    fn null_token_counts_become_zero_and_everything_else_is_untouched() {
        // (name, input, expected usage fields, untouched)
        type Case<'a> = (&'a str, &'a str, Vec<(&'a str, i64)>, bool);
        let cases: Vec<Case> = vec![
            ("all token counts null", r#"{"type":"response.completed","response":{"usage":{"total_tokens":null,"input_tokens":null,"output_tokens":null}}}"#, vec![("total_tokens", 0), ("input_tokens", 0), ("output_tokens", 0)], false),
            ("only total_tokens null", r#"{"type":"response.completed","response":{"usage":{"total_tokens":null}}}"#, vec![("total_tokens", 0)], false),
            ("non-null preserved", r#"{"type":"response.completed","response":{"usage":{"total_tokens":154,"input_tokens":120,"output_tokens":34}}}"#, vec![("total_tokens", 154), ("input_tokens", 120), ("output_tokens", 34)], true),
            ("partial null", r#"{"type":"response.completed","response":{"usage":{"total_tokens":null,"input_tokens":100,"output_tokens":50}}}"#, vec![("total_tokens", 0), ("input_tokens", 100), ("output_tokens", 50)], false),
            ("prompt and completion null", r#"{"type":"response.completed","response":{"usage":{"prompt_tokens":null,"completion_tokens":null,"total_tokens":null}}}"#, vec![("prompt_tokens", 0), ("completion_tokens", 0), ("total_tokens", 0)], false),
            ("nested details null", r#"{"type":"response.completed","response":{"usage":{"total_tokens":100,"input_tokens":100,"output_tokens":0,"input_tokens_details":{"cached_tokens":null}}}}"#, vec![("total_tokens", 100), ("input_tokens", 100), ("output_tokens", 0)], false),
            ("top-level usage", r#"{"id":"resp_1","object":"response","status":"completed","usage":{"total_tokens":null,"input_tokens":null,"output_tokens":null}}"#, vec![("total_tokens", 0), ("input_tokens", 0), ("output_tokens", 0)], false),
            ("SSE frame null", "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"total_tokens\":null,\"input_tokens\":null,\"output_tokens\":null}}}\n\n", vec![("total_tokens", 0), ("input_tokens", 0), ("output_tokens", 0)], false),
            ("SSE frame non-null", "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"total_tokens\":42,\"input_tokens\":30,\"output_tokens\":12}}}\n\n", vec![("total_tokens", 42), ("input_tokens", 30), ("output_tokens", 12)], true),
        ];
        for (name, input, fields, untouched) in cases {
            let got = sanitize_null_usage(input.as_bytes());
            if untouched {
                assert_eq!(got.as_ref(), input.as_bytes(), "{name}");
            }
            assert!(!String::from_utf8_lossy(&got).contains("null"), "{name}: {}", String::from_utf8_lossy(&got));
            let parsed = payload(&got);
            let usage = parsed
                .get("usage")
                .or_else(|| parsed.pointer("/response/usage"))
                .unwrap_or_else(|| panic!("{name}: no usage in {parsed}"));
            for (field, want) in fields {
                assert_eq!(usage[field], json!(want), "{name}: {field}");
            }
            if name == "nested details null" {
                assert_eq!(usage["input_tokens_details"]["cached_tokens"], json!(0));
            }
        }
        for input in [
            r#"{"type":"response.output_text.delta","delta":"hi"}"#,
            r#"{"type":"response.completed","response":{"usage":null}}"#,
        ] {
            assert_eq!(sanitize_null_usage(input.as_bytes()).as_ref(), input.as_bytes(), "{input}");
        }
    }

    #[tokio::test]
    async fn a_frame_split_over_two_chunks_is_still_sanitized() {
        let frame = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"total_tokens\":null}}}\n\n";
        let (head, tail) = frame.split_at(60);
        let chunks = vec![
            Ok::<_, std::io::Error>(Bytes::from(head.to_owned())),
            Ok(Bytes::from(tail.to_owned())),
        ];
        let response = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(futures::stream::iter(chunks)))
            .expect("response");
        let body = axum::body::to_bytes(sanitize_response(response).await.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains(r#""total_tokens":0"#) && !text.contains("null"), "{text}");
    }
}
