use busbar_providers::beta_headers::{merge_anthropic_beta, with_header};
use std::collections::HashMap;

// go: internal/providers/beta_headers_test.go::TestMergeAnthropicBeta
#[test]
fn go_merge_anthropic_beta() {
    for (name, values, expected) in [
        (
            "append caller flags",
            vec!["claude-code-20250219,effort-2025-11-24", "some-new-beta"],
            "claude-code-20250219,effort-2025-11-24,some-new-beta",
        ),
        (
            "deduplicate flags",
            vec!["claude-code-20250219", "claude-code-20250219,other"],
            "claude-code-20250219,other",
        ),
        ("trim whitespace/drop empty", vec![" a , ,b ", ""], "a,b"),
        ("no values", vec![], ""),
        ("only empty values", vec!["", " , "], ""),
    ] {
        assert_eq!(
            merge_anthropic_beta(values.iter().copied()),
            expected,
            "{name}"
        );
    }
}

// go: internal/providers/beta_headers_test.go::TestWithHeader_DoesNotMutateSharedMap
#[test]
fn go_with_header_does_not_mutate_shared_map() {
    let shared = HashMap::from([("Anthropic-Beta".to_owned(), "a".to_owned())]);
    let got = with_header(&shared, "x-claude-code-session-id", "sess-1");
    assert_eq!(
        got.get("x-claude-code-session-id").map(String::as_str),
        Some("sess-1")
    );
    assert!(!shared.contains_key("x-claude-code-session-id"));
    assert_eq!(got.get("Anthropic-Beta").map(String::as_str), Some("a"));
}
