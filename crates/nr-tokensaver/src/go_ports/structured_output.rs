use super::*;

// go: internal/tokensaver/structured_output_test.go::TestRTK_NeverCorruptsStructuredOutput
#[test]
fn never_corrupts_structured_output() {
    for body in [
        "{\n  \"html_url\": \"https://github.com/owner/repo/issues/1\",\n  \"title\": \"feat: x\",\n  \"body\": \"line one\"\n}",
        "{\n  \"items\": [1, 2, 3],\n  \"body\": \"line one\"\n}",
        "[\n  { \"number\": 1, \"title\": \"feat: x\" },\n  { \"number\": 2, \"body\": \"second\" }\n]",
    ] {
        let res = detailed(body, "");
        assert_eq!(res.text, body, "structured output was rewritten");
        assert_eq!(res.saved_tokens, 0);
    }
}

// go: internal/tokensaver/structured_output_test.go::TestLoadFilters_AllDeclaredPatternsCompile
#[test]
fn all_declared_patterns_compile() {
    for f in crate::filters() {
        match f.id.as_str() {
            "git-diff" => assert!(!f.errors.is_empty(), "git-diff compiled 0 errorPatterns"),
            "gh" | "kubectl" => {
                assert!(!f.commands.is_empty(), "{} lost its command patterns", f.id)
            }
            _ => {}
        }
    }
}

// go: internal/tokensaver/structured_output_test.go::TestMatchFilter_ProseStillMatches
#[test]
fn prose_still_matches() {
    let cfg = RTKConfig::default();
    assert!(
        crate::match_filter(
            "total 0\nFAIL src/app.test.ts\n  ● Test suite failed",
            "",
            &cfg
        )
        .is_some()
    );
    let m = crate::match_filter("nothing structured or noisy here at all", "", &cfg)
        .expect("generic fallback");
    assert_eq!(m.id, "generic-output");
    assert!(!m.id.contains("json"));
}
