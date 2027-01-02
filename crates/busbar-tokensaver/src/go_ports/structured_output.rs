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

#[test]
fn dedup_keeps_nested_closing_braces() {
    let cfg = RTKConfig::default();
    // Spaced words, so the base64 stage has no run to collapse.
    let row = "word ".repeat(120);
    // Identical lines and differing indents, in JSON that names a log-filter trigger.
    let json = format!(
        "{{\n \"a\": {{\n  \"b\": {{\n   \"c\": [\n    1,\n    1,\n    1,\n    \"npm WARN {row}\"\n   ]\n  }}\n }}\n}}"
    );
    assert_eq!(crate::compress_text(&json, "", "Bash", &cfg).text, json);
    let code = "        }\n    }\n}";
    assert_eq!(crate::deduplicate_lines(code), (code.to_owned(), false));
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
