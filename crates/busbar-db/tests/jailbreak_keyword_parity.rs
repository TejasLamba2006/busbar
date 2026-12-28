use busbar_db::repo::{JailbreakKeyword, KeywordRule, normalize_jailbreak_keywords, word_matches};

#[test]
fn test_jailbreak_word_match() {
    let cases = [
        ("bare model", "deepseek", "deepseek", true),
        (
            "provider slash model",
            "providera/deepseek",
            "deepseek",
            true,
        ),
        (
            "suffixed variant",
            "providerx/deepseek-4-pro",
            "deepseek",
            true,
        ),
        ("colon tag", "tkh/mimo-v2.6-flash:free", "mimo", true),
        (
            "multi token run",
            "providerx/deepseek-4-pro",
            "deepseek-4",
            true,
        ),
        (
            "provider qualified keyword",
            "providera/deepseek",
            "providera/deepseek",
            true,
        ),
        ("suffix is not a token", "deepseekia", "deepseek", false),
        ("prefix is not a token", "notdeepseek", "deepseek", false),
        ("mid word", "deepseek", "seek", false),
        ("unrelated", "openai/gpt-4o", "deepseek", false),
        ("empty keyword", "deepseek", "", false),
    ];
    for (case, id, keyword, expected) in cases {
        assert_eq!(word_matches(id, keyword), expected, "{case}");
    }
}

#[test]
fn test_jailbreak_word_match_is_case_insensitive() {
    assert!(word_matches("providerx/DeepSeek-4-Pro", "deepseek"));
    assert!(word_matches("providerx/deepseek-4-pro", "DeepSeek"));
}

#[test]
fn test_jailbreak_keyword_rule_modes() {
    let cases = [
        (
            "partial matches suffix",
            "deepseek",
            "seek",
            "partial",
            true,
        ),
        ("partial ignores case", "DEEPSEEK", "seek", "partial", true),
        ("partial misses", "gpt-4o", "seek", "partial", false),
        ("regex anchored", "deepseek-v4", "^deepseek", "regex", true),
        (
            "regex anchored misses",
            "providerx/deepseek",
            "^deepseek",
            "regex",
            false,
        ),
        (
            "regex alternation",
            "providerx/deepseek-4-pro",
            "^(providera|providerx)/",
            "regex",
            true,
        ),
        (
            "regex default case-insensitive",
            "DeepSeek-V4",
            "^deepseek",
            "regex",
            true,
        ),
        (
            "regex explicit case-sensitive miss",
            "deepseek-v4",
            r"(?i)^deep(?-i)Seek",
            "regex",
            false,
        ),
        (
            "regex explicit case-sensitive match",
            "deepSeek-v4",
            r"(?i)^deep(?-i)Seek",
            "regex",
            true,
        ),
        ("empty rule", "deepseek", "", "", false),
        ("empty id", "", "deepseek", "", false),
    ];
    for (case, id, text, mode, expected) in cases {
        let rule = KeywordRule::new(
            "p",
            &JailbreakKeyword {
                text: text.into(),
                mode: mode.into(),
            },
        )
        .expect("valid rule");
        assert_eq!(rule.matches(id), expected, "{case}");
    }
}

#[test]
fn test_new_jailbreak_keyword_rule_rejects_bad_regex() {
    assert!(
        KeywordRule::new(
            "p",
            &JailbreakKeyword {
                text: "(unclosed".into(),
                mode: "regex".into(),
            }
        )
        .is_err()
    );
}

#[test]
fn test_normalize_jailbreak_keywords() {
    assert!(
        normalize_jailbreak_keywords(&[])
            .expect("empty list")
            .is_empty()
    );
    assert_eq!(
        normalize_jailbreak_keywords(&[JailbreakKeyword {
            text: "  DeepSeek ".into(),
            mode: String::new(),
        }])
        .expect("normalize word"),
        [JailbreakKeyword {
            text: "deepseek".into(),
            mode: String::new(),
        }]
    );
    assert_eq!(
        normalize_jailbreak_keywords(&[
            JailbreakKeyword {
                text: "SEEK".into(),
                mode: "partial".into(),
            },
            JailbreakKeyword {
                text: r"^Deep\Seek$".into(),
                mode: "regex".into(),
            },
            JailbreakKeyword {
                text: "deepseek".into(),
                mode: String::new(),
            },
            JailbreakKeyword {
                text: "DeepSeek".into(),
                mode: String::new(),
            },
        ])
        .expect("normalize list"),
        [
            JailbreakKeyword {
                text: "seek".into(),
                mode: "partial".into(),
            },
            JailbreakKeyword {
                text: r"^Deep\Seek$".into(),
                mode: "regex".into(),
            },
            JailbreakKeyword {
                text: "deepseek".into(),
                mode: String::new(),
            },
        ]
    );
    assert!(
        normalize_jailbreak_keywords(&[JailbreakKeyword {
            text: "   ".into(),
            mode: String::new(),
        }])
        .is_err()
    );
    assert!(
        normalize_jailbreak_keywords(&[JailbreakKeyword {
            text: "deepseek".into(),
            mode: "fuzzy".into(),
        }])
        .is_err()
    );
    assert!(
        normalize_jailbreak_keywords(&[JailbreakKeyword {
            text: "(unclosed".into(),
            mode: "regex".into(),
        }])
        .is_err()
    );
    assert!(
        normalize_jailbreak_keywords(&[JailbreakKeyword {
            text: "x".repeat(201),
            mode: String::new(),
        }])
        .is_err()
    );
}

#[test]
fn test_normalize_jailbreak_keywords_rejects_too_many() {
    let rules = (0..21)
        .map(|i| JailbreakKeyword {
            text: format!("rule-{i}"),
            mode: String::new(),
        })
        .collect::<Vec<_>>();
    assert!(normalize_jailbreak_keywords(&rules).is_err());
}
