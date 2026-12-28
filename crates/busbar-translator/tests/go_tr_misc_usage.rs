#![allow(clippy::type_complexity)]
use busbar_translator::shared::response_usage::{cached_tokens_from_json, parse_ollama_usage};

// go: internal/translator/ollama_usage_test.go::TestParseOllamaUsage
#[test]
fn parse_ollama_usage_table() {
    // (name, body, expected (prompt, completion, cached) or None)
    let cases: [(&str, &str, Option<(u64, u64, u64)>); 8] = [
        (
            "cache hit",
            r#"{"done":true,"response":"hi","prompt_eval_count":100,"eval_count":20,"prompt_eval_cached_count":64}"#,
            Some((100, 20, 64)),
        ),
        (
            "no cache hit",
            r#"{"done":true,"prompt_eval_count":100,"eval_count":20,"prompt_eval_cached_count":0}"#,
            Some((100, 20, 0)),
        ),
        (
            "cached absent",
            r#"{"done":true,"prompt_eval_count":100,"eval_count":20}"#,
            Some((100, 20, 0)),
        ),
        (
            "intermediate chunk",
            r#"{"done":false,"response":"partial"}"#,
            None,
        ),
        (
            "intermediate chunk with counters",
            r#"{"done":false,"prompt_eval_count":100,"eval_count":5}"#,
            None,
        ),
        (
            "done with no counters",
            r#"{"done":true,"error":"model not found"}"#,
            None,
        ),
        (
            "openai body",
            r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
            None,
        ),
        ("malformed", "not json", None),
    ];
    for (name, body, want) in cases {
        let got = parse_ollama_usage(body.as_bytes())
            .map(|u| (u.prompt_tokens, u.completion_tokens, u.cached_tokens));
        assert_eq!(got, want, "{name}");
    }
}

// go: internal/translator/ollama_usage_test.go::TestParseOllamaUsage_CachedIsNotSubtracted
#[test]
fn ollama_cached_tokens_are_not_subtracted_from_the_prompt() {
    let usage = parse_ollama_usage(
        br#"{"done":true,"prompt_eval_count":1000,"eval_count":50,"prompt_eval_cached_count":900}"#,
    )
    .unwrap();
    assert_eq!(
        usage.prompt_tokens, 1000,
        "the cache read must stay included"
    );
    assert_eq!(usage.cached_tokens, 900);
}

// go: internal/translator/ollama_usage_test.go::TestCachedTokensFromJSON_ReadsOllamaShape
#[test]
fn cached_tokens_from_json_reads_ollama_shape() {
    let cases = [
        (r#"{"prompt_eval_cached_count":512}"#, 512),
        (r#"{"prompt_eval_count":100}"#, 0),
        (r#"{"cached_tokens":10,"prompt_eval_cached_count":512}"#, 10),
        (r#"{"prompt_eval_cached_count":null}"#, 0),
        ("not json", 0),
    ];
    for (body, want) in cases {
        assert_eq!(cached_tokens_from_json(body.as_bytes()), want, "{body}");
    }
}
