//! Port of `internal/proxy/empty_success.go`: a 200 is not proof of an answer.

use serde_json::value::RawValue;

use crate::zero_content::{Fields, array_len, looks_like_sse, parse_object, raw};

/// Go `EmptyUpstreamError`: `(status, message)` for a 200 body that carries no completion.
pub(crate) fn empty_upstream_error(body: &[u8]) -> Option<(u16, String)> {
    let trimmed = body.trim_ascii();
    let bad_gateway = |message: String| Some((502, message));
    if trimmed.is_empty() {
        return bad_gateway("upstream returned an empty body with status 200".into());
    }
    if looks_like_sse(trimmed) {
        return None;
    }
    if trimmed[0] != b'{' {
        return bad_gateway(format!(
            "upstream returned {} instead of a completion with status 200",
            describe_body_kind(trimmed)
        ));
    }
    let Some(probe) = parse_object(trimmed) else {
        return bad_gateway("upstream returned an unparseable body with status 200".into());
    };
    if let Some(message) = error_envelope_message(raw(&probe, "error")) {
        let status = error_envelope_status(raw(&probe, "error"));
        return Some((
            status,
            format!("upstream answered 200 with an error: {message}"),
        ));
    }
    missing_completion(&probe).map(|reason| {
        (
            502,
            format!("upstream answered 200 without a completion: {reason}"),
        )
    })
}

/// Rejects successful upstream bodies that cannot produce an answer.
pub fn empty_success_error(body: &[u8]) -> Option<String> {
    empty_upstream_error(body).map(|(_, message)| message)
}

fn describe_body_kind(trimmed: &[u8]) -> &'static str {
    let head = String::from_utf8_lossy(&trimmed[..trimmed.len().min(512)]).to_ascii_lowercase();
    if head.contains("<html") || head.contains("<!doctype") {
        "an HTML error page"
    } else {
        "a non-JSON body"
    }
}

fn carries_value(raw: Option<&str>) -> bool {
    let Some(raw) = raw.filter(|raw| !raw.is_empty() && *raw != "null") else {
        return false;
    };
    match raw.as_bytes()[0] {
        b'"' => serde_json::from_str::<String>(raw).is_ok_and(|text| !text.trim().is_empty()),
        b'[' => array_len(raw).is_some_and(|len| len > 0),
        b'{' => serde_json::from_str::<Fields>(raw).is_ok_and(|fields| !fields.is_empty()),
        _ => true,
    }
}

fn carries_answer(message: Option<&str>) -> bool {
    let Some(fields) = message.and_then(|raw| parse_object(raw.as_bytes())) else {
        return false;
    };
    [
        "content",
        "tool_calls",
        "function_call",
        "reasoning_content",
        "reasoning",
        "reasoning_details",
        "refusal",
    ]
    .into_iter()
    .any(|key| carries_value(raw(&fields, key)))
}

fn missing_completion(probe: &Fields) -> Option<&'static str> {
    if let Some(choices) = raw(probe, "choices") {
        // A shape this probe does not model is relayed, not guessed at.
        let items: Vec<Fields> = serde_json::from_str(choices).ok()?;
        let Some(choice) = items.first() else {
            return Some("choices is empty");
        };
        let text = raw(choice, "text").and_then(|raw| serde_json::from_str::<String>(raw).ok());
        if text.is_some_and(|text| !text.is_empty())
            || carries_answer(raw(choice, "message"))
            || carries_answer(raw(choice, "delta"))
        {
            return None;
        }
        let finish =
            raw(choice, "finish_reason").and_then(|raw| serde_json::from_str::<String>(raw).ok());
        return (finish.as_deref() != Some("length"))
            .then_some("the first choice carries no content, tool call or reasoning");
    }
    if let Some(content) = raw(probe, "content") {
        if carries_value(Some(content)) {
            return None;
        }
        let stop =
            raw(probe, "stop_reason").and_then(|raw| serde_json::from_str::<String>(raw).ok());
        return (stop.as_deref() != Some("max_tokens")).then_some("content is empty");
    }
    if let Some(output) = raw(probe, "output") {
        let status = raw(probe, "status").and_then(|raw| serde_json::from_str::<String>(raw).ok());
        let terminal = matches!(
            status.as_deref(),
            Some("incomplete" | "failed" | "cancelled" | "cancelling")
        );
        return (serde_json::from_str::<Vec<&RawValue>>(output)
            .is_ok_and(|items| items.is_empty())
            && !terminal)
            .then_some("output is empty");
    }
    Some("no choices, content or output")
}

fn error_envelope_message(raw: Option<&str>) -> Option<String> {
    let raw = raw.filter(|raw| !raw.is_empty() && *raw != "null")?;
    if let Some(envelope) = parse_object(raw.as_bytes()) {
        let text = |name: &str| {
            crate::zero_content::raw(&envelope, name)
                .and_then(|raw| serde_json::from_str::<String>(raw).ok())
                .filter(|text| !text.is_empty())
        };
        return Some(
            text("message")
                .or_else(|| text("type"))
                .unwrap_or_else(|| "error object".into()),
        );
    }
    Some(
        serde_json::from_str::<String>(raw)
            .ok()
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| "error object".into()),
    )
}

fn error_envelope_status(raw: Option<&str>) -> u16 {
    let status = raw
        .and_then(|raw| parse_object(raw.as_bytes()))
        .and_then(|envelope| crate::zero_content::raw(&envelope, "status").map(str::to_owned))
        .and_then(|status| {
            serde_json::from_str::<f64>(&status).ok().or_else(|| {
                serde_json::from_str::<String>(&status)
                    .ok()?
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .map(|n| n as f64)
            })
        });
    status
        .map(|status| status as i64)
        .filter(|status| (400..=599).contains(status))
        .map_or(502, |status| status as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_empty_responses_and_preserves_answers() {
        for (body, empty) in [
            (br#"{"choices":[]}"#.as_slice(), true),
            (br#"{"choices":[{"message":{"content":"hi"}}]}"#, false),
            (br#"{"content":[],"stop_reason":"max_tokens"}"#, false),
            (br#"{"error":{"message":"quota"}}"#, true),
            (br#"data: [DONE]"#, false),
        ] {
            assert_eq!(
                empty_success_error(body).is_some(),
                empty,
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn keeps_provider_error_status_and_case_insensitive_envelopes() {
        let status = |body: &[u8]| empty_upstream_error(body).map(|(status, _)| status);
        assert_eq!(status(br#"{"Error":{"Status":" 429 "}}"#), Some(429));
        assert_eq!(status(br#"{"error":{"code":429}}"#), Some(502));
        assert_eq!(status(br#"{"error":{"status":399}}"#), Some(502));
        assert_eq!(status(br#"{"error":{"status":600}}"#), Some(502));
    }
}
