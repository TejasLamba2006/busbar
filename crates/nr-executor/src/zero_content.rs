//! Port of `internal/proxy/empty_success_zerocontent.go`: does a finished 2xx JSON body carry any
//! usable content? Fields stay raw text so JavaScript truthiness of the `message` value can be
//! decided on a number Go (and serde's `Value`) refuse to decode, such as `1e400`.

use std::collections::BTreeMap;

use serde_json::value::RawValue;

pub(crate) type Fields = BTreeMap<String, Box<RawValue>>;

/// Parse a JSON object keeping every member as raw text; repairs the invalid UTF-8 and lone
/// surrogates Go's `handlerutil.UpstreamBody` options tolerate.
pub(crate) fn parse_object(body: &[u8]) -> Option<Fields> {
    let text = String::from_utf8_lossy(body);
    // Raw members are not decoded at this level, so a lone surrogate must be repaired up front.
    if text.contains("\\ud") || text.contains("\\uD") {
        return serde_json::from_str(&crate::lenient_json::replace_lone_surrogates(&text)).ok();
    }
    serde_json::from_str(&text).ok()
}

/// Case-insensitive member lookup returning the raw JSON text.
pub(crate) fn raw<'a>(fields: &'a Fields, name: &str) -> Option<&'a str> {
    fields
        .get(name)
        .or_else(|| {
            fields
                .iter()
                .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
        })
        .map(|value| value.get().trim())
}

pub(crate) fn looks_like_sse(body: &[u8]) -> bool {
    let trimmed = body.trim_ascii_start();
    trimmed.starts_with(b"data:") || trimmed.starts_with(b"event:")
}

/// JS `choice.message || choice.delta`: absent, null, false, 0 and "" read the delta too.
pub(crate) fn message_falls_through_to_delta(raw: Option<&str>) -> bool {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return true;
    };
    match raw.as_bytes()[0] {
        b'n' | b'f' => true,
        b't' | b'{' | b'[' => false,
        b'"' => raw == "\"\"",
        // Out-of-range numbers parse to +-inf (truthy) or 0 (falsy), as JSON.parse does.
        _ => raw.parse::<f64>().is_ok_and(|number| number == 0.0),
    }
}

fn string_value(raw: &str) -> Option<String> {
    serde_json::from_str(raw).ok()
}

pub(crate) fn array_len(raw: &str) -> Option<usize> {
    serde_json::from_str::<Vec<&RawValue>>(raw)
        .ok()
        .map(|items| items.len())
}

fn is_null(raw: Option<&str>) -> bool {
    raw.is_none_or(|raw| raw.is_empty() || raw == "null")
}

fn has_content(raw: Option<&str>) -> bool {
    let Some(raw) = raw.filter(|raw| !is_null(Some(raw))) else {
        return false;
    };
    match raw.as_bytes()[0] {
        b'"' => string_value(raw).is_some_and(|text| !text.trim().is_empty()),
        b'[' => array_len(raw).is_some_and(|len| len > 0),
        _ => false,
    }
}

pub(crate) fn has_tool_calls(tool_calls: Option<&str>, function_call: Option<&str>) -> bool {
    tool_calls.is_some_and(|raw| raw.starts_with('[') && array_len(raw).is_some_and(|len| len > 0))
        || !is_null(function_call)
}

fn has_reasoning(raw: Option<&str>) -> bool {
    raw.is_some_and(|raw| raw.starts_with('"'))
        && string_value(raw.unwrap_or_default()).is_some_and(|text| !text.trim().is_empty())
}

fn has_reasoning_details(raw: Option<&str>) -> bool {
    let Some(raw) = raw.filter(|raw| !is_null(Some(raw))) else {
        return false;
    };
    match raw.as_bytes()[0] {
        b'"' => has_reasoning(Some(raw)),
        b'[' => array_len(raw).is_some_and(|len| len > 0),
        _ => false,
    }
}

/// The message (or, when the message is falsy, delta) object of `choices[0]`.
pub(crate) fn first_choice_message(choices: &str) -> Option<Option<Fields>> {
    let items: Vec<Fields> = serde_json::from_str(choices).ok()?;
    let choice = items.first()?;
    let mut message = raw(choice, "message");
    if message_falls_through_to_delta(message) {
        message = raw(choice, "delta");
    }
    Some(message.and_then(|raw| parse_object(raw.as_bytes())))
}

/// Go `IsZeroContentResponse`.
pub fn is_zero_content_response(body: &[u8]) -> bool {
    let trimmed = body.trim_ascii();
    if trimmed.first() != Some(&b'{') || looks_like_sse(trimmed) {
        return false;
    }
    let Some(probe) = parse_object(trimmed) else {
        return false;
    };
    if let Some(choices) = raw(&probe, "choices").filter(|raw| raw.starts_with('['))
        && let Ok(items) = serde_json::from_str::<Vec<Fields>>(choices)
    {
        let Some(choice) = items.first() else {
            return true;
        };
        let mut message = raw(choice, "message");
        if message_falls_through_to_delta(message) {
            message = raw(choice, "delta");
        }
        let fields = message
            .and_then(|raw| parse_object(raw.as_bytes()))
            .unwrap_or_default();
        let has_answer = has_content(raw(&fields, "content"))
            || has_tool_calls(raw(&fields, "tool_calls"), raw(&fields, "function_call"))
            || has_reasoning(raw(&fields, "reasoning_content"))
            || has_reasoning_details(raw(&fields, "reasoning_details"));
        let finish = raw(choice, "finish_reason")
            .filter(|raw| raw.starts_with('"'))
            .and_then(string_value)
            .unwrap_or_default();
        let normal = matches!(
            finish.as_str(),
            "stop" | "length" | "tool_calls" | "function_call"
        );
        if !has_answer && !normal {
            return true;
        }
    }
    if let Some(content) = raw(&probe, "content").filter(|raw| raw.starts_with('[')) {
        #[derive(serde::Deserialize)]
        struct Block {
            r#type: Option<String>,
            text: Option<String>,
            thinking: Option<String>,
        }
        let stop_reason = match raw(&probe, "stop_reason") {
            None | Some("null") => Some(String::new()),
            Some(raw) => string_value(raw),
        };
        if let (Ok(blocks), Some(stop_reason)) =
            (serde_json::from_str::<Vec<Block>>(content), stop_reason)
        {
            let nonblank =
                |text: &Option<String>| text.as_deref().is_some_and(|text| !text.trim().is_empty());
            let has_content = blocks.iter().any(|block| match block.r#type.as_deref() {
                Some("text") => nonblank(&block.text),
                Some("tool_use") => true,
                Some("thinking") => nonblank(&block.thinking),
                _ => false,
            });
            if !has_content && matches!(stop_reason.as_str(), "" | "in_progress" | "incomplete") {
                return true;
            }
        }
    }
    false
}
