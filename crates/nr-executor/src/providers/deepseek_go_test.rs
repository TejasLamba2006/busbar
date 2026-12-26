use serde_json::{Value, json};

use super::*;

fn parse(body: &str) -> Value {
    serde_json::from_str(body).expect("test body parses")
}

// go: internal/proxy/executor/deepseek_test.go::TestNormalizeDeepSeekThinkingToolChoice
#[test]
fn normalize_deep_seek_thinking_tool_choice() {
    let base = r#"{"model":"deepseek-v4-flash","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"run"}}]"#;
    // (name, body, downgraded to auto)
    let rows = [
        ("forced required downgrades to auto", format!(r#"{base},"tool_choice":"required"}}"#), true),
        (
            "named object downgrades to auto",
            format!(r#"{base},"tool_choice":{{"type":"function","function":{{"name":"run"}}}}}}"#),
            true,
        ),
        ("auto passes through", format!(r#"{base},"tool_choice":"auto"}}"#), false),
        ("none passes through", format!(r#"{base},"tool_choice":"none"}}"#), false),
        (
            "no tools keeps forced choice",
            r#"{"model":"deepseek-v4-flash","messages":[{"role":"user","content":"hi"}],"tool_choice":"required"}"#.to_owned(),
            false,
        ),
        (
            "explicit disabled thinking keeps forced choice",
            format!(r#"{base},"tool_choice":"required","thinking":{{"type":"disabled"}}}}"#),
            false,
        ),
        (
            "reasoning effort none keeps forced choice",
            format!(r#"{base},"tool_choice":"required","reasoning_effort":"none"}}"#),
            false,
        ),
    ];
    for (name, body, want_auto) in rows {
        let before = parse(&body);
        let mut out = before.clone();
        normalize_thinking_tool_choice(&mut out);
        if want_auto {
            assert_eq!(out["tool_choice"], "auto", "{name}");
        } else {
            assert_eq!(out, before, "{name}: body changed when it should not");
        }
    }
}

// go: internal/proxy/executor/deepseek_test.go::TestNormalizeDeepSeekThinkingToolChoice_MalformedJSON
#[test]
fn normalize_deep_seek_thinking_tool_choice_malformed_json() {
    // The executor holds the body as parsed JSON; a body that is not an object has no choice to relax.
    let before = json!("{not-json");
    let mut out = before.clone();
    normalize_thinking_tool_choice(&mut out);
    assert_eq!(out, before, "malformed input must be returned untouched");
}

// go: internal/proxy/executor/deepseek_test.go::TestDowngradeForcedToolChoice
#[test]
fn downgrade_forced_tool_choice_rows() {
    let base = r#"{"model":"stealth/tinsel-alpha","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"run"}}]"#;
    let rows = [
        ("required passes through", format!(r#"{base},"tool_choice":"required"}}"#), false),
        (
            "named object downgrades to auto",
            format!(r#"{base},"tool_choice":{{"type":"function","function":{{"name":"run"}}}}}}"#),
            true,
        ),
        ("hosted web_search pin downgrades to auto", format!(r#"{base},"tool_choice":{{"type":"web_search"}}}}"#), true),
        ("auto passes through", format!(r#"{base},"tool_choice":"auto"}}"#), false),
        ("none passes through", format!(r#"{base},"tool_choice":"none"}}"#), false),
    ];
    for (name, body, want_auto) in rows {
        let before = parse(&body);
        let mut out = before.clone();
        let changed = downgrade_forced_tool_choice(&mut out);
        assert_eq!(changed, want_auto, "{name}");
        if want_auto {
            assert_eq!(out["tool_choice"], "auto", "{name}");
            assert_eq!(out["tools"].as_array().map(Vec::len), Some(1), "declared tools must survive: {out}");
        } else {
            assert_eq!(out, before, "{name}: body changed when it should not");
        }
    }
}

// go: internal/proxy/executor/deepseek_test.go::TestDowngradeForcedToolChoice_MalformedJSON
#[test]
fn downgrade_forced_tool_choice_malformed_json() {
    let before = json!("{not-json");
    let mut out = before.clone();
    assert!(!downgrade_forced_tool_choice(&mut out));
    assert_eq!(out, before, "malformed input must be returned untouched");
}

// go: internal/proxy/executor/deepseek_schema_downgrade_test.go::TestDowngradeJsonSchemaToJSONObject
#[test]
fn downgrade_json_schema_to_json_object() {
    let mut body = parse(
        r#"{"model":"deepseek-chat","response_format":{"type":"json_schema","json_schema":{"name":"test","schema":{"type":"object"}}}}"#,
    );
    downgrade_json_schema(&mut body);
    assert_eq!(body["response_format"], json!({"type":"json_object"}));

    for unchanged in [
        r#"{"response_format":{"type":"json_object"}}"#,
        r#"{"model":"deepseek-chat"}"#,
        r#"{"response_format":{"type":"text"}}"#,
    ] {
        let before = parse(unchanged);
        let mut out = before.clone();
        downgrade_json_schema(&mut out);
        assert_eq!(out, before, "{unchanged}");
    }
    // A body that is not an object stays as it is.
    let mut text = json!("not json");
    downgrade_json_schema(&mut text);
    assert_eq!(text, json!("not json"));
}

// go: internal/proxy/executor/deepseek_test.go::TestDowngradeRejectedToolChoice
#[test]
fn downgrade_rejected_tool_choice_rows() {
    let named = r#"{"model":"temporary-model","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"run"}}],"tool_choice":{"type":"function","function":{"name":"run"}}}"#;
    let required = r#"{"model":"temporary-model","tool_choice":"required"}"#;
    let rows: [(&str, u16, &str, &str, bool); 6] = [
        ("structured unsupported code", 400, r#"{"error":{"code":"unsupported_tool_choice"}}"#, named, true),
        (
            "prose supports-only refusal",
            400,
            r#"{"error":{"message":"This model supports only tool_choice \"auto\", \"required\" or \"none\""}}"#,
            named,
            true,
        ),
        ("422 structured refusal", 422, "unsupported_tool_choice", named, true),
        ("other 400 untouched", 400, r#"{"error":{"message":"invalid schema"}}"#, named, false),
        ("non-400 untouched", 429, "unsupported_tool_choice", named, false),
        ("accepted required untouched", 400, "unsupported_tool_choice", required, false),
    ];
    for (name, status, detail, body, want_retry) in rows {
        let mut bytes = Bytes::from(body.to_owned());
        let retried = downgrade_rejected_tool_choice(&mut bytes, status, detail.as_bytes());
        assert_eq!(retried, want_retry, "{name}");
        if want_retry {
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["tool_choice"], "auto", "{name}");
        } else {
            assert_eq!(bytes, body.as_bytes(), "{name}: non-retry body changed");
        }
    }
}
