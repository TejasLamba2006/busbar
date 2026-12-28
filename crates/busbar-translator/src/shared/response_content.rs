//! Response-side content helpers shared by the stream translators (Go `translator/response_content.go`).

use serde_json::Value;

/// Unwraps Cline/Clinepass `{"success":true,"data":{...}}` into the inner object's bytes. Any
/// other body (failed envelope, non-object data, invalid JSON) is returned untouched.
pub fn unwrap_cline_envelope(body: &[u8]) -> &[u8] {
    #[derive(serde::Deserialize)]
    struct Envelope<'a> {
        #[serde(default)]
        success: bool,
        #[serde(borrow, default)]
        data: Option<&'a serde_json::value::RawValue>,
    }
    match serde_json::from_slice::<Envelope>(body) {
        Ok(Envelope {
            success: true,
            data: Some(data),
        }) if data.get().starts_with('{') => data.get().as_bytes(),
        _ => body,
    }
}

/// Go `extractLeadingJSONObject` (#4733): some upstreams answer a non-streaming request with one
/// valid JSON object followed by a stray SSE frame (`{...}data: [DONE]`). Returns that object when
/// there is trailing content after it, `None` for a clean or unbalanced body.
pub fn extract_leading_json_object(body: &[u8]) -> Option<&[u8]> {
    let start = body.iter().position(|&byte| byte == b'{')?;
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for (offset, &byte) in body[start..].iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' => escaped = true,
            b'"' => in_string = !in_string,
            b'{' if !in_string => depth += 1,
            b'}' if !in_string => {
                // A `}` before any `{` cannot occur: the scan starts on one.
                depth -= 1;
                if depth == 0 {
                    let end = start + offset + 1;
                    let candidate = &body[start..end];
                    let trailing = !body[end..].trim_ascii().is_empty();
                    return (trailing
                        && serde_json::from_slice::<serde::de::IgnoredAny>(candidate).is_ok())
                    .then_some(candidate);
                }
            }
            _ => {}
        }
    }
    None
}

/// Reasoning text of a Chat delta across the shapes vendors use: `reasoning_content`,
/// `reason_result`, `reasoning`, then `reasoning_details` (bare strings or `{text|content}`
/// objects, concatenated). The first non-empty source wins.
pub fn extract_reasoning_text(delta: &Value) -> String {
    for key in ["reasoning_content", "reason_result", "reasoning"] {
        if let Some(text) = delta
            .get(key)
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            return text.to_owned();
        }
    }
    delta
        .get("reasoning_details")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|detail| match detail {
            Value::String(text) => Some(text.as_str()),
            _ => ["text", "content"]
                .iter()
                .filter_map(|key| detail.get(*key).and_then(Value::as_str))
                .find(|text| !text.is_empty()),
        })
        .collect()
}
