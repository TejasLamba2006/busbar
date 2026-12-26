use serde_json::{Map, Value};

const V2_CHAT_KEY_ORDER: [&str; 6] = [
    "model",
    "messages",
    "tools",
    "stream",
    "stream_options",
    "max_completion_tokens",
];

pub(crate) fn marshal_stable(value: &Value) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(value)
}

/// Go `opencodeReferenceFingerprint`: `OPENCODE_V2_REFERENCE_FINGERPRINT=1` opts the free lane into
/// the reference client's body layout.
pub(crate) fn opencode_reference_fingerprint() -> bool {
    reference_flag(std::env::var("OPENCODE_V2_REFERENCE_FINGERPRINT").ok().as_deref())
}

/// Only the exact value "1" turns the layout on, so a typo cannot flip the fingerprint.
fn reference_flag(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Go `marshalOpenCodeFreeChatBody`: the reference key order only when the reference fingerprint
/// is on, so the default lane keeps the exact bytes it has always sent (sorted keys).
pub(crate) fn marshal_open_code_free_chat_body(
    body: &Map<String, Value>,
) -> Result<Vec<u8>, serde_json::Error> {
    marshal_open_code_free_chat_body_for(body, opencode_reference_fingerprint())
}

fn marshal_open_code_free_chat_body_for(
    body: &Map<String, Value>,
    reference: bool,
) -> Result<Vec<u8>, serde_json::Error> {
    if reference {
        marshal_open_code_v2_chat(body)
    } else {
        serde_json::to_vec(body)
    }
}

pub(crate) fn marshal_open_code_v2_chat(
    body: &Map<String, Value>,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut output = Vec::with_capacity(512);
    output.push(b'{');
    let mut first = true;
    for key in V2_CHAT_KEY_ORDER.into_iter().chain(
        body.keys()
            .filter(|key| !V2_CHAT_KEY_ORDER.contains(&key.as_str()))
            .map(String::as_str),
    ) {
        let Some(value) = body.get(key) else { continue };
        if !first {
            output.push(b',');
        }
        first = false;
        serde_json::to_writer(&mut output, key)?;
        output.push(b':');
        serde_json::to_writer(&mut output, value)?;
    }
    output.push(b'}');
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // go: internal/proxy/executor/opencode_stealth_fingerprint_test.go::TestOpencodeStealthCacheKey_SeparatesFingerprints
    #[test]
    fn only_the_exact_value_one_enables_the_reference_fingerprint() {
        assert!(!reference_flag(None), "off by default");
        assert!(!reference_flag(Some("")));
        assert!(reference_flag(Some("1")));
        for value in ["true", "yes", "0", "on"] {
            assert!(!reference_flag(Some(value)), "{value:?} must not enable the reference layout");
        }
    }

    // go: internal/proxy/executor/opencode_stealth_fingerprint_test.go::TestMarshalOpenCodeFreeChatBody_FlagGated
    #[test]
    fn free_chat_body_order_is_gated_by_the_reference_flag() {
        let body = json!({"model":"m","messages":[],"stream":true,"max_completion_tokens":32000,"alpha":1});
        let body = body.as_object().unwrap();
        let default = marshal_open_code_free_chat_body_for(body, false).unwrap();
        assert_eq!(default, marshal_stable(&Value::Object(body.clone())).unwrap(), "default lane must keep marshal_stable's order");
        assert_eq!(
            String::from_utf8(default.clone()).unwrap(),
            r#"{"alpha":1,"max_completion_tokens":32000,"messages":[],"model":"m","stream":true}"#
        );
        let reference = marshal_open_code_free_chat_body_for(body, true).unwrap();
        assert_eq!(reference, marshal_open_code_v2_chat(body).unwrap(), "reference lane must use the v2 leading order");
        assert_ne!(reference, default, "the two orders must differ, or the flag does nothing");
    }

    // go: internal/proxy/executor/marshal_stable_test.go::TestMarshalOpenCodeV2Chat_LeadingKeyOrder
    #[test]
    fn marshal_v2_chat_keeps_leading_key_order_and_sorted_tail() {
        let body = json!({
            "temperature": 0.2,
            "model": "glm-5.3-flash-free",
            "max_completion_tokens": 32000,
            "stream": true,
            "messages": [{"role":"user", "content":"hi"}],
            "stream_options": {"include_usage": true},
            "tools": [],
            "top_p": 1
        });
        let bytes = marshal_open_code_v2_chat(body.as_object().unwrap()).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let positions = V2_CHAT_KEY_ORDER.map(|key| text.find(&format!("\"{key}\"")).unwrap());
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(text.find("\"temperature\"").unwrap() < text.find("\"top_p\"").unwrap());
    }

    // go: internal/proxy/executor/marshal_stable_test.go::TestMarshalOpenCodeV2Chat_SkipsAbsentKeys
    // go: internal/proxy/executor/marshal_stable_test.go::TestMarshalOpenCodeV2Chat_NoLeadingKeys
    // go: internal/proxy/executor/marshal_stable_test.go::TestMarshalOpenCodeV2Chat_IsDeterministic
    #[test]
    fn marshal_v2_chat_keeps_absent_keys_absent_and_is_deterministic() {
        let body = json!({"model":"m", "messages":[], "zeta":1, "alpha":2});
        let first = marshal_open_code_v2_chat(body.as_object().unwrap()).unwrap();
        assert!(!String::from_utf8_lossy(&first).contains("max_completion_tokens"));
        for _ in 0..20 {
            assert_eq!(
                marshal_open_code_v2_chat(body.as_object().unwrap()).unwrap(),
                first
            );
        }
        let no_leading = json!({"zeta":1,"alpha":2});
        assert_eq!(
            marshal_open_code_v2_chat(no_leading.as_object().unwrap()).unwrap(),
            br#"{"alpha":2,"zeta":1}"#
        );
    }
}
