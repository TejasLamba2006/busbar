use busbar_db::repo::{
    clamp_combo_member_attempt_cap, combo_member_attempt_cap_for, split_wildcard_member,
};
use busbar_db::settings::{ProviderOverrides, SettingsData, normalize_provider_overrides};
use std::collections::BTreeMap;

#[test]
fn test_split_wildcard_member() {
    let cases = [
        ("*", "", true),
        (" * ", "", true),
        ("zai/*", "zai", true),
        (" zai/* ", "zai", true),
        ("zai/glm-9", "", false),
        ("zai/", "", false),
        ("a/b/*", "", false),
        ("", "", false),
    ];
    for (entry, provider, wildcard) in cases {
        assert_eq!(
            split_wildcard_member(entry),
            (provider, wildcard),
            "{entry:?}"
        );
    }
}

#[test]
fn test_combo_wildcard_members() {
    // Wildcard extraction keeps provider-scoped entries sorted before the global wildcard.
    let rows = [
        r#"["zai/*", "zai/glm-9", "*"]"#,
        r#"["zai/*", "groq/*"]"#,
        r#"["zai/glm-9"]"#,
    ];
    let mut members = std::collections::BTreeSet::new();
    for row in rows {
        let models: Vec<String> = serde_json::from_str(row).expect("combo model list");
        for model in models {
            if split_wildcard_member(&model).1 {
                members.insert(model);
            }
        }
    }
    let mut got = members.into_iter().collect::<Vec<_>>();
    got.sort_by_key(|member| (member == "*", member.clone()));
    assert_eq!(got, ["groq/*", "zai/*", "*"]);
}

#[test]
fn test_provider_overrides_security_semantics() {
    for name in ["X-Custom", "X-`Backtick`", "X-!#$%&'*+-.^_`|~"] {
        assert!(
            normalize_provider_overrides(&BTreeMap::from([(name.to_owned(), "v".into())])).is_ok(),
            "{name}"
        );
    }
    for name in ["X-T:value", "X T", "X-T\r\nInjected: 1"] {
        assert!(
            normalize_provider_overrides(&BTreeMap::from([(name.to_owned(), "v".into())])).is_err(),
            "{name}"
        );
    }
    for value in ["a\0b", "a\u{7f}b", "a\rb", "a\nb", "a\u{7}b"] {
        assert!(
            normalize_provider_overrides(&BTreeMap::from([("X-T".into(), value.into())])).is_err(),
            "{value:?}"
        );
    }
    assert!(normalize_provider_overrides(&BTreeMap::from([("X-T".into(), "a\tb".into())])).is_ok());
    assert!(
        normalize_provider_overrides(&BTreeMap::from([
            ("X-Token".into(), "A".into()),
            ("x-token".into(), "B".into())
        ]))
        .is_err()
    );
    assert!(
        normalize_provider_overrides(&BTreeMap::from([
            ("X-Token".into(), "A".into()),
            ("x-token".into(), "A".into())
        ]))
        .is_ok()
    );
    for name in [
        "Authorization",
        "Cookie",
        "Host",
        "Content-Length",
        "Transfer-Encoding",
    ] {
        assert!(
            normalize_provider_overrides(&BTreeMap::from([(name.into(), "v".into())])).is_err(),
            "{name}"
        );
    }
}

#[test]
fn test_combo_member_attempt_cap_for() {
    let mut settings = SettingsData {
        combo_member_attempt_cap: 4,
        ..Default::default()
    };
    assert_eq!(combo_member_attempt_cap_for(Some(&settings), "groq"), 4);
    settings.provider_overrides.insert(
        "groq".into(),
        ProviderOverrides {
            combo_member_attempt_cap: Some(0),
            ..Default::default()
        },
    );
    assert_eq!(combo_member_attempt_cap_for(Some(&settings), "groq"), 0);
    assert_eq!(combo_member_attempt_cap_for(None, "groq"), 0);
    assert_eq!(clamp_combo_member_attempt_cap(99), 10);
}
