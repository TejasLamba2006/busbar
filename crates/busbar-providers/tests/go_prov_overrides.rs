use busbar_providers::{caps, r#override};

// go: internal/providers/capsoverride_test.go::TestNormalizeModelCapsOverride
#[test]
fn normalize_model_caps_override() {
    for (name, input, want) in [
        (
            "booleans kept",
            r#"{"vision":true,"tools":false,"forcedToolChoice":false}"#,
            r#"{"vision":true,"tools":false,"forcedToolChoice":false}"#,
        ),
        ("string booleans dropped", r#"{"vision":"true"}"#, "{}"),
        (
            "numeric string accepted",
            r#"{"contextWindow":"200000"}"#,
            r#"{"contextWindow":200000}"#,
        ),
        ("fractional dropped", r#"{"maxOutput":1024.5}"#, "{}"),
        ("zero auto", r#"{"contextWindow":0}"#, "{}"),
        (
            "above ceiling dropped",
            r#"{"contextWindow":10000001}"#,
            "{}",
        ),
        (
            "at ceiling kept",
            r#"{"contextWindow":10000000}"#,
            r#"{"contextWindow":10000000}"#,
        ),
        (
            "unknown keys dropped",
            r#"{"vision":true,"nonsense":1}"#,
            r#"{"vision":true}"#,
        ),
        ("null means auto", r#"{"vision":null}"#, "{}"),
    ] {
        let got = r#override::decode_caps_override(input.as_bytes())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = r#override::decode_caps_override(want.as_bytes()).unwrap();
        assert_eq!(got, expected, "{name}");
    }
    assert!(r#override::decode_caps_override(b"null").is_err());
}

// go: internal/providers/capsoverride_test.go::TestCapsOverrideModelKey
#[test]
fn caps_override_model_key() {
    for (input, want) in [
        ("claude-x", "claude-x"),
        ("vendor/claude-x", "claude-x"),
        ("vendor/claude-x:free", "claude-x"),
        ("CLAUDE-X", "claude-x"),
        ("hf:openai/gpt-oss-120b", "gpt-oss-120b"),
    ] {
        assert_eq!(r#override::model_key(input), want);
    }
}

// go: internal/providers/capsoverride_test.go::TestOverrideAppliesToCapabilities
#[test]
fn override_applies_to_capabilities() {
    let override_row = r#override::ModelCapsOverride {
        vision: Some(true),
        forced_tool_choice: Some(false),
        context_window: Some(500_000),
        ..r#override::ModelCapsOverride::default()
    };
    let mut got = caps::Capabilities {
        reasoning: true,
        context_window: 128_000,
        ..caps::Capabilities::default()
    };
    override_row.apply_to_capabilities(&mut got);
    assert!(got.vision && got.reasoning);
    assert_eq!(got.forced_tool_choice, Some(false));
    assert_eq!(got.context_window, 500_000);
    let mut detail = caps::CapabilitiesDetail::default();
    override_row.apply_to_detail(&mut detail);
    assert_eq!(detail.forced_tool_choice, Some(false));
}

// go: internal/providers/capsoverride_test.go::TestOverrideAppliesToCapabilities_NilReceiver
#[test]
fn override_nil_equivalent_is_default_noop() {
    let row = r#override::ModelCapsOverride::default();
    let mut got = caps::Capabilities::default();
    row.apply_to_capabilities(&mut got);
    assert!(!got.vision);
}
