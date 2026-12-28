//! Credentials and (opt-in) PII never reach the stored request details (Go
//! `request_detail_redaction.go`, `request_detail_row.go`, `stored_pii.go`).
//!
//! This is not the operator's outbound policy: that decides what may leave the gateway, this
//! decides what the gateway keeps about itself, so the secrets pass is always on.

use std::borrow::Cow;
use std::sync::LazyLock;

use busbar_policy::guardrails::{
    Action, Engine, PiiMode, has_secret_shape, redact_stored_pii, stored_pii_mode,
    stored_pii_redaction_enabled,
};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// An inline image longer than a stored message is cut to a corrupt fragment, so it is replaced
/// by a reference instead (same bound as the per-message truncation).
const MAX_INLINE_IMAGE_LEN: usize = busbar_policy::constants::MAX_MESSAGE_CONTENT_LEN;

static SECRET_ENGINE: LazyLock<Engine> = LazyLock::new(|| Engine::new(&["secrets"], Action::Mask));

static DATA_IMAGE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)^data:(image/[-A-Za-z0-9_.+/]+);base64,(.*)$").expect("static pattern")
});

/// The same credential masks over one string a client is about to be shown.
pub(crate) fn redact_secrets(text: &str) -> String {
    let mut value = Value::String(text.to_owned());
    SECRET_ENGINE.scan_json(&mut value);
    match value {
        Value::String(text) => text,
        _ => String::new(),
    }
}

/// Mask credential-shaped strings and compact oversized inline images in a marshaled detail row.
/// Unchanged bytes come back as they went in, so a row with nothing to hide is not re-encoded.
pub(crate) fn redact_detail_row(row: Vec<u8>) -> Vec<u8> {
    // Go `redactStoredSecrets`: the credential masks run first, then the image compaction and the
    // opt-in PII pass over what is left, so a credential keeps its `[REDACTED]` mask.
    let pii = stored_pii_redaction_enabled();
    let secret = may_hold_secret(&row);
    let image = row.windows(11).any(|w| w == b"data:image/");
    if !secret && !image && !pii {
        return row;
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&row) else {
        return row;
    };
    if secret {
        SECRET_ENGINE.scan_json(&mut value);
    }
    compact_oversized_images(&mut value);
    let pii_changed = pii && redact_pii(&mut value);
    if !secret && !image && !pii_changed {
        return row;
    }
    serde_json::to_vec(&value).unwrap_or(row)
}

/// The same pass over a failure payload that is still a decoded value.
pub(crate) fn redact_failure_payload(mut payload: Value) -> Value {
    if payload.as_object().is_none_or(|map| map.is_empty()) {
        return payload;
    }
    // Go `redactStoredSecrets`: the credential gate reads the payload as it came, and a payload
    // that fires it has its credentials masked before the image compaction and the PII pass, so
    // a credential keeps its own `[REDACTED]` mask rather than a PII class marker.
    let wire = serde_json::to_vec(&payload).unwrap_or_default();
    if may_hold_secret(&wire) {
        SECRET_ENGINE.scan_json(&mut payload);
    }
    compact_oversized_images(&mut payload);
    redact_pii(&mut payload);
    payload
}

/// Run the opt-in PII pass and report the classes it found: in warn mode that report is the
/// only effect, in redact mode it is the audit line that says what was replaced.
fn redact_pii(value: &mut Value) -> bool {
    let (changed, classes) = redact_stored_pii(value);
    if !classes.is_empty() {
        let mode = match stored_pii_mode() {
            PiiMode::Redact => "redact",
            PiiMode::Warn => "warn",
            PiiMode::Off => "off",
        };
        tracing::warn!(mode, classes = %classes.join(","), "stored request detail carries PII");
    }
    changed
}

fn compact_oversized_images(value: &mut Value) {
    match value {
        Value::String(text) if text.len() > MAX_INLINE_IMAGE_LEN => {
            if let Some(reference) = image_reference(text) {
                *value = reference;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(compact_oversized_images),
        Value::Object(map) => map.values_mut().for_each(compact_oversized_images),
        _ => {}
    }
}

/// Go `collapseOversizedDataURLForLog`: an inline image longer than a stored message becomes a
/// reference; any other string (including an oversized non-image one) is left to the caller.
pub(crate) fn collapse_oversized_data_url_for_log(text: &str) -> Option<Value> {
    if text.len() <= MAX_INLINE_IMAGE_LEN {
        return None;
    }
    image_reference(text)
}

/// Mime, size, a 16-hex fingerprint and a short head: enough to recognise the image across rows,
/// never its bytes.
fn image_reference(text: &str) -> Option<Value> {
    let captures = DATA_IMAGE_URL.captures(text)?;
    let payload = &captures[2];
    let digest = hex::encode(Sha256::digest(payload.as_bytes()));
    Some(json!({
        "_omniroute_image_ref": true,
        "mime": &captures[1],
        "base64Bytes": payload.len(),
        "sha256": &digest[..16],
        "head": String::from_utf8_lossy(&text.as_bytes()[..64]),
    }))
}

/// The secret gate over a row without its own masked key and key id: both member names contain
/// a gate literal and would otherwise send every logged row through the full scan.
fn may_hold_secret(row: &[u8]) -> bool {
    has_secret_shape(&strip_member(&strip_member(row, "apiKey"), "apiKeyId"))
}

/// Remove one member whose value is a plain JSON string, so the secret gate reads neither its
/// key nor its value: the masked `apiKey` (`sk-...`) would otherwise trip the gate on every
/// logged row. Any other shape comes back unchanged, which only makes the gate over-approximate.
fn strip_member<'a>(bytes: &'a [u8], key: &str) -> Cow<'a, [u8]> {
    let needle = format!("\"{key}\":");
    let Some(start) = bytes
        .windows(needle.len())
        .position(|w| w == needle.as_bytes())
    else {
        return Cow::Borrowed(bytes);
    };
    let value = start + needle.len();
    if bytes.get(value) != Some(&b'"') {
        return Cow::Borrowed(bytes);
    }
    for (offset, byte) in bytes[value + 1..].iter().enumerate() {
        match byte {
            // An escape makes the first quote found the wrong one.
            b'\\' => return Cow::Borrowed(bytes),
            b'"' => {
                let mut end = value + 1 + offset + 1;
                let mut from = start;
                // Swallow one adjacent comma so the object stays valid whichever side it is on.
                if bytes.get(end) == Some(&b',') {
                    end += 1;
                } else if start > 0 && bytes[start - 1] == b',' {
                    from -= 1;
                }
                let mut out = Vec::with_capacity(bytes.len() - (end - from));
                out.extend_from_slice(&bytes[..from]);
                out.extend_from_slice(&bytes[end..]);
                return Cow::Owned(out);
            }
            _ => {}
        }
    }
    Cow::Borrowed(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static PII_ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Go `piiEnvs(t, false)`: the process-wide PII switch is off for a test that reads the
    /// credential masks, and no other test flips it meanwhile.
    fn pii_off() -> std::sync::MutexGuard<'static, ()> {
        let guard = PII_ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        unsafe {
            std::env::set_var("PII_RESPONSE_SANITIZATION", "");
            std::env::set_var("PII_RESPONSE_SANITIZATION_MODE", "");
        }
        guard
    }

    /// The typed row the success path stores (Go `detailRowFixture`).
    fn detail_row_fixture() -> crate::usage_log::DetailRowInput {
        crate::usage_log::DetailRowInput {
            id: "1-gpt-test".into(),
            provider: "openai".into(),
            model: "gpt-test".into(),
            connection_id: "conn-1".into(),
            conn_name: "mock".into(),
            api_key: crate::usage_log::mask_api_key("sk-mock-key-1234"),
            api_key_id: "8c156abe-0d74-42ee-80f5-61bf2184b76d".into(),
            status: "success".into(),
            timestamp: "2026-12-03T00:00:00.000Z".into(),
            started_at: "2026-12-03T00:00:00.000Z".into(),
            ended_at: "2026-12-03T00:00:01.000Z".into(),
            ttft_ms: 5,
            total_ms: 42,
            tokens: crate::usage_log::DetailTokens {
                prompt_tokens: 7,
                completion_tokens: 3,
                ..Default::default()
            },
            messages: vec![crate::usage_log::LoggedMessage {
                role: "user".into(),
                content: "hi".into(),
                ..Default::default()
            }],
            response_content: "Hello world".into(),
            ..Default::default()
        }
    }

    // go: internal/handlers/chat/request_detail_row_test.go::TestRequestDetailRowStillMasksAPastedCredential
    #[test]
    // go: internal/handlers/chat/secret_gate_masked_key_test.go::TestRedactStoredSecretsStillMasksAPastedCredential
    fn a_pasted_credential_is_masked_in_the_stored_row() {
        let _pii = pii_off();
        let pasted = ["sk-", "live-", "abcdefghijklmnopqrstuvwxyz012345"].concat();
        let mut input = detail_row_fixture();
        input.response_content = format!("use my key {pasted}");
        input.messages = vec![crate::usage_log::LoggedMessage {
            role: "user".into(),
            content: format!("Authorization: {pasted}"),
            ..Default::default()
        }];
        let raw = serde_json::to_vec(&crate::usage_log::request_detail_row(&input)).expect("row JSON");
        let masked = redact_detail_row(raw.clone());
        assert_ne!(masked, raw, "a pasted credential was not detected");
        let text = String::from_utf8(masked).expect("stored row UTF-8");
        assert!(!text.contains(&pasted), "the pasted credential survived: {text}");
        assert!(text.contains("[REDACTED]"), "the row carries no mask where the credential was: {text}");
    }

    // go: internal/handlers/chat/request_detail_row_test.go::TestRequestDetailRowSkipsTheWalkWhenOnlyItsMaskedKeyCarriesALiteral
    #[test]
    // go: internal/handlers/chat/secret_gate_masked_key_test.go::TestRedactStoredSecretsSkipsWalkWhenOnlyTheMaskedKeyCarriesALiteral
    fn a_row_with_nothing_to_hide_is_not_reencoded() {
        let _pii = pii_off();
        let input = detail_row_fixture();
        let raw = serde_json::to_vec(&crate::usage_log::request_detail_row(&input)).expect("row JSON");
        assert!(has_secret_shape(&raw), "the fixture does not fire the gate, so the fast path is not exercised");
        assert!(!may_hold_secret(&raw));
        assert_eq!(redact_detail_row(raw.clone()), raw, "the walk ran on a row with no credential");
    }

    #[test]
    fn an_oversized_inline_image_becomes_a_reference() {
        let _pii = pii_off();
        let url = format!("data:image/png;base64,{}", "QUJD".repeat(300));
        let out = redact_failure_payload(json!({"response": {"content": url}}));
        let reference = &out["response"]["content"];
        assert_eq!(reference["_omniroute_image_ref"], true);
        assert_eq!(reference["mime"], "image/png");
        assert_eq!(reference["base64Bytes"], 1200);
    }

    // go: internal/handlers/chat/request_detail_row_test.go::TestStripJSONMemberCoversItsEdgeCases
    #[test]
    fn strip_member_covers_safe_and_declined_shapes() {
        let middle = br#"{"a":"1","apiKey":"sk-mock-***","b":"2"}"#;
        let got = strip_member(middle, "apiKey");
        assert_eq!(&*got, br#"{"a":"1","b":"2"}"#);
        let row: Value = serde_json::from_slice(&got).expect("spliced object stays valid");
        assert!(row.get("apiKey").is_none());
        assert_eq!(&*strip_member(br#"{"a":"1","apiKey":"sk-x"}"#, "apiKey"), br#"{"a":"1"}"#);
        // A shape it declines comes back as the very same bytes, not a copy.
        let escaped = br#"{"apiKey":"a\"b","b":"2"}"#;
        assert!(matches!(strip_member(escaped, "apiKey"), Cow::Borrowed(bytes) if bytes == escaped));
        let number = br#"{"apiKey":7,"b":"2"}"#;
        assert!(matches!(strip_member(number, "apiKey"), Cow::Borrowed(bytes) if bytes == number));
        let missing = br#"{"a":"1"}"#;
        assert!(matches!(strip_member(missing, "apiKey"), Cow::Borrowed(bytes) if bytes == missing));
    }

    // go: internal/handlers/chat/request_detail_image_compaction_test.go::TestRedactStoredSecretsCompactsOversizedImage
    #[test]
    fn stored_secret_pass_compacts_oversized_image_and_drops_payload_tail() {
        let _pii = pii_off();
        let b64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".repeat(40);
        let payload = json!({"request":{"messages":[{"role":"user","content":[
            {"type":"text","text":"look at this"},
            {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{b64}")}}
        ]}]}});
        let output = redact_detail_row(serde_json::to_vec(&payload).expect("payload JSON"));
        let text = String::from_utf8(output).expect("stored UTF-8");
        assert!(text.contains("_omniroute_image_ref"), "image reference marker missing: {text}");
        // The reference keeps only the 64-char head; the payload beyond it must be gone.
        assert!(!text.contains(&b64[64 - "data:image/png;base64,".len()..]), "base64 bytes leaked");
        let row: Value = serde_json::from_str(&text).expect("stored row JSON");
        let reference = &row["request"]["messages"][0]["content"][1]["image_url"]["url"];
        assert_eq!(reference["mime"], "image/png");
        assert_eq!(reference["base64Bytes"], b64.len());
        assert_eq!(reference["sha256"], &hex::encode(Sha256::digest(b64.as_bytes()))[..16]);
        assert!(reference["head"].as_str().expect("head").len() <= 64);
    }

    // go: internal/handlers/chat/request_detail_image_compaction_test.go::TestRedactStoredSecretsKeepsSmallImageInline
    #[test]
    fn stored_secret_pass_keeps_small_inline_image_inline() {
        let _pii = pii_off();
        let small = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB";
        let payload = json!({"request":{"messages":[{"content":small}]}});
        let output = redact_detail_row(serde_json::to_vec(&payload).expect("payload JSON"));
        let row: Value = serde_json::from_slice(&output).expect("stored row JSON");
        assert_eq!(row["request"]["messages"][0]["content"], small);
        assert!(!String::from_utf8(output).expect("stored UTF-8").contains("_omniroute_image_ref"));
    }

    // go: internal/handlers/chat/stored_pii_test.go::TestRedactStoredSecretsMasksPIIOnlyWhenEnabled
    // go: internal/handlers/chat/stored_pii_test.go::TestRedactStoredDetailBytesMasksPIIOnlyWhenEnabled
    #[test]
    fn stored_detail_pii_redaction_is_opt_in() {
        let _guard = PII_ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let row = br#"{"id":"r1","status":"ok","response":{"content":"mail billing@acme-corp.com now"},"tokens":{"prompt_tokens":4}}"#.to_vec();

        unsafe {
            std::env::set_var("PII_RESPONSE_SANITIZATION", "");
            std::env::set_var("PII_RESPONSE_SANITIZATION_MODE", "");
        }
        assert_eq!(redact_detail_row(row.clone()), row, "PII pass must stay off by default");
        // The failure path stores the request and the response text verbatim.
        let failure = json!({
            "request": {"messages": [{"role": "user", "content": "mail billing@acme-corp.com now"}]},
            "response": {"content": "write to billing@acme-corp.com"},
            "tokens": {"prompt_tokens": 12}
        });
        let off = redact_failure_payload(failure.clone()).to_string();
        assert!(!off.contains("[EMAIL_REDACTED]"), "the pass is off but a marker appeared: {off}");

        unsafe {
            std::env::set_var("PII_RESPONSE_SANITIZATION", "true");
            std::env::set_var("PII_RESPONSE_SANITIZATION_MODE", "redact");
        }
        let on = redact_failure_payload(failure).to_string();
        assert!(on.contains("[EMAIL_REDACTED]"), "an enabled pass left the address in place: {on}");
        assert!(!on.contains("acme-corp"), "the address survived the mask: {on}");
        let text = String::from_utf8(redact_detail_row(row)).expect("stored row UTF-8");
        assert!(text.contains("[EMAIL_REDACTED]"), "PII marker missing: {text}");
        assert!(!text.contains("billing@acme-corp.com"), "email leaked: {text}");
        unsafe {
            std::env::set_var("PII_RESPONSE_SANITIZATION", "");
            std::env::set_var("PII_RESPONSE_SANITIZATION_MODE", "");
        }
    }

    // go: internal/handlers/chat/stored_pii_test.go::TestRedactStoredSecretsMasksCredentialAndPIITogether
    #[test]
    fn stored_detail_redacts_credentials_and_pii_together() {
        let _guard = PII_ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        unsafe {
            std::env::set_var("PII_RESPONSE_SANITIZATION", "true");
            std::env::set_var("PII_RESPONSE_SANITIZATION_MODE", "redact");
        }
        let payload = json!({"messages":[{"role":"user","content":"key sk-abcdefghijklmnopqrstuvwx mail billing@acme-corp.com"}]});
        let row = serde_json::to_vec(&payload).expect("stored row JSON");
        let text = String::from_utf8(redact_detail_row(row)).expect("stored row UTF-8");
        assert!(text.contains("[EMAIL_REDACTED]"), "email missing redaction: {text}");
        assert!(text.contains("[REDACTED]"), "credential missing redaction: {text}");
        let failure = redact_failure_payload(payload).to_string();
        assert!(failure.contains("[EMAIL_REDACTED]") && failure.contains("[REDACTED]"), "failure payload: {failure}");
        unsafe {
            std::env::set_var("PII_RESPONSE_SANITIZATION", "");
            std::env::set_var("PII_RESPONSE_SANITIZATION_MODE", "");
        }
    }

    // go: internal/handlers/chat/request_detail_image_compaction_test.go::TestCollapseOversizedDataURLForLog
    #[test]
    fn collapse_oversized_data_url_obeys_threshold_and_preserves_non_images() {
        assert!(collapse_oversized_data_url_for_log(&"x".repeat(MAX_INLINE_IMAGE_LEN)).is_none());
        assert!(collapse_oversized_data_url_for_log(&"z".repeat(MAX_INLINE_IMAGE_LEN + 1)).is_none());
        let b64 = "QUJD".repeat(MAX_INLINE_IMAGE_LEN / 4 + 10);
        let reference = collapse_oversized_data_url_for_log(&format!("data:image/png;base64,{b64}")).expect("image reference");
        assert_eq!(reference["_omniroute_image_ref"], true);
        assert_eq!(reference["mime"], "image/png");
        assert_eq!(reference["base64Bytes"], b64.len());
        assert_eq!(reference["sha256"], &hex::encode(Sha256::digest(b64.as_bytes()))[..16]);
        assert!(reference["head"].as_str().expect("head").starts_with("data:image/png;base64,"));
        assert!(reference["head"].as_str().expect("head").len() <= 64);
    }

    // go: internal/handlers/chat/request_detail_row_test.go::TestRequestDetailRowCompactsOversizedResponseImage
    #[test]
    fn stored_detail_response_image_is_compacted() {
        let _pii = pii_off();
        assert!(collapse_oversized_data_url_for_log("Hello world").is_none(), "an ordinary response was rewritten");
        let oversize = format!("data:image/png;base64,{}", "A".repeat(70_000));
        let reference = collapse_oversized_data_url_for_log(&oversize).expect("an oversized inline image survived");
        assert_eq!(reference["_omniroute_image_ref"], true);
        assert_eq!(reference["base64Bytes"], 70_000);
    }

    // go: internal/handlers/chat/request_detail_redaction_test.go::TestRedactStoredSecretsMasksCredentialShapes
    #[test]
    fn stored_secret_pass_masks_supported_credential_shapes() {
        let _pii = pii_off();
        let pasted = ["sk-", "ant-api03-1234567890abcdefghijklmnop"].concat();
        let bearer = ["Bea", "rer "].concat();
        let typed = vec![crate::usage_log::LoggedMessage {
            role: "user".into(),
            content: format!("Authorization: {bearer}{pasted}"),
            ..Default::default()
        }];
        let message = |content: String| json!({"request":{"messages":[{"role":"user","content":content}]}});
        for (name, payload) in [
            ("sk- key in message text", message(["use ", "sk-proj", "1234567890abcdefghijklmnop"].concat())),
            ("bearer header in message text", message(format!("Authorization: {bearer}abcdefghijklmnopqrstuvwx"))),
            ("aws key id in message text", message(["AKIA", "A1B2A1B2A1B2A1B2"].concat())),
            ("labelled secret as a top-level value", json!({"client_secret": (["s3cr3t-", "value-1234567890abcdef"].concat())})),
            ("credential in the typed message slice the usage path builds", json!({"request":{"messages":typed}})),
        ] {
            let before = serde_json::to_vec(&payload).expect("payload JSON");
            let after = String::from_utf8(redact_detail_row(before.clone())).expect("stored UTF-8");
            assert_ne!(after.as_bytes(), before.as_slice(), "{name}: payload unchanged after redaction");
            assert!(after.contains("[REDACTED]"), "{name}: payload not masked: {after}");
            assert!(!after.contains(&pasted), "{name}: pasted key survives: {after}");
        }
    }

    // go: internal/handlers/chat/request_detail_redaction_test.go::TestRedactStoredSecretsKeepsCleanTypedPayload
    #[test]
    fn clean_typed_detail_payload_keeps_its_values_and_wire_bytes() {
        let _pii = pii_off();
        let messages = vec![crate::usage_log::LoggedMessage {
            role: "user".into(),
            content: "explain quicksort in two sentences".into(),
            ..Default::default()
        }];
        let payload = json!({
            "model": "mock/mock-model",
            "protocol": "openai",
            "request": {"max_tokens": 512, "messages": messages},
            "tokens": {"prompt": 31, "completion": 14}
        });
        let original = serde_json::to_vec(&payload).expect("typed payload JSON");
        let output = redact_detail_row(original.clone());
        assert_eq!(output, original, "clean typed payload was re-encoded");
        let row: Value = serde_json::from_slice(&output).expect("stored payload JSON");
        assert_eq!(payload.as_object().expect("payload object").len(), row.as_object().expect("stored object").len());
        assert_eq!(row["model"], "mock/mock-model");
        assert_eq!(row["protocol"], "openai");
        assert_eq!(row["request"]["max_tokens"], 512);
        assert_eq!(row["request"]["messages"][0]["role"], "user");
        assert_eq!(row["request"]["messages"][0]["content"], "explain quicksort in two sentences");
        assert_eq!(row["tokens"]["prompt"], 31);
        assert_eq!(row["tokens"]["completion"], 14);
    }

}
