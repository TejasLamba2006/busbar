use super::*;

const SAMPLES: &[&str] = &[
    "plain ASCII",
    "quote: \" and slash \\",
    "tab\there and new\nline",
    "naïve — 中文",
    "https://host.invalid/a?b=1#frag",
    "\u{0000}\u{0001}\u{001f}\u{007f}",
    "\u{0080}\u{009f}\u{2028}\u{2029}",
];

#[test]
// go: internal/clientconfig/scalar_test.go::TestJSONCQuoteRoundTrip
fn jsonc_quote_round_trip() {
    for value in SAMPLES {
        let encoded = quote(value);
        assert_eq!(serde_json::from_str::<String>(&encoded).unwrap(), *value);
    }
}

#[test]
// go: internal/clientconfig/scalar_test.go::TestTOMLQuoteRoundTrip
fn toml_quote_round_trip() {
    for value in SAMPLES {
        let encoded = toml_edit::Value::from(*value).to_string();
        let doc = format!("value = {encoded}")
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        assert_eq!(doc["value"].as_str(), Some(*value));
    }
}

#[test]
// go: internal/clientconfig/scalar_test.go::TestYAMLQuoteRoundTrip
fn yaml_quote_round_trip() {
    let encoded = yaml_quote("quoted \"text\" and line\nbreak");
    assert_eq!(encoded, "\"quoted \\\"text\\\" and line\\nbreak\"");
    assert_eq!(yaml_quote("中文"), "\"中文\"");
    assert_eq!(yaml_quote("\u{0080}"), "\"\\u0080\"");
}

#[test]
// go: internal/clientconfig/scalar_test.go::TestQuoteIsStable
fn quote_patch_is_byte_stable_across_repatches() {
    for value in SAMPLES {
        let json_initial = format!("{{\"base_url\":{}}}\n", quote(value));
        let first = jsonc::set(&json_initial, &["base_url"], &quote(value)).unwrap();
        let second = jsonc::set(&first, &["base_url"], &quote(value)).unwrap();
        assert_eq!(second, first);

        let toml_initial = format!("base_url = {}\n", toml_edit::Value::from(*value));
        let path = ["base_url".to_owned()];
        let first = toml::set_string(&toml_initial, &path, value).unwrap();
        let second = toml::set_string(&first, &path, value).unwrap();
        assert_eq!(second, first);

        let yaml_value = yaml_quote(value);
        let yaml_initial = format!("providers:\n  test: {{baseUrl: {yaml_value}, apiKey: k}}\n");
        let first = yaml::set_provider(
            &yaml_initial,
            "test",
            &format!("{{baseUrl: {yaml_value}, apiKey: k}}"),
        )
        .unwrap();
        let second = yaml::set_provider(
            &first,
            "test",
            &format!("{{baseUrl: {yaml_value}, apiKey: k}}"),
        )
        .unwrap();
        assert_eq!(second, first);
    }
}
