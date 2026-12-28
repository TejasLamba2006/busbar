use busbar_translator::{
    claude::usage::{claude_usage_to_openai, parse_claude_usage, parse_openai_usage},
    responses::parse_responses_usage,
    shared::cache_write::{
        cache_creation_source, cache_creation_tokens, normalize_responses_context_usage,
    },
};
use serde_json::{Value, json};

#[test]
fn test_cache_creation_tokens_from_usage() {
    let cases = [
        (
            json!({"prompt_tokens":5000,"cache_creation_input_tokens":1911}),
            Some(1911),
        ),
        (
            json!({"prompt_tokens_details":{"cache_creation_input_tokens":1911}}),
            Some(1911),
        ),
        (
            json!({"input_tokens_details":{"cache_creation_input_tokens":1911}}),
            Some(1911),
        ),
        (
            json!({"prompt_tokens_details":{"cache_creation_tokens":7},"input_tokens_details":{"cache_creation_tokens":9}}),
            Some(7),
        ),
        (
            json!({"prompt_tokens_details":{"cache_creation_tokens":7},"input_tokens_details":{"cache_write_tokens":9}}),
            Some(7),
        ),
        (
            json!({"input_tokens_details":{"cache_write_tokens":1911}}),
            Some(1911),
        ),
        (json!({"cache_write_tokens":1911}), Some(1911)),
        (
            json!({"cache_creation_input_tokens":10,"prompt_tokens_details":{"cache_creation_tokens":7},"input_tokens_details":{"cache_write_tokens":9}}),
            Some(10),
        ),
        (json!({"cache_creation_input_tokens":0}), Some(0)),
        (json!({"prompt_tokens":5}), None),
        (
            json!({"prompt_tokens_details":{"cache_write_tokens":1911}}),
            Some(1911),
        ),
        (
            json!({"input_tokens_details":{"cache_write_tokens":1911}}),
            Some(1911),
        ),
    ];
    for (usage, expected) in cases {
        assert_eq!(cache_creation_tokens(&usage), expected);
    }
    assert_eq!(cache_creation_tokens(&Value::Null), None);
}

#[test]
fn test_cache_creation_in_prompt() {
    let cases = [
        (
            json!({"prompt_tokens_details":{"cache_creation_tokens":20,"cache_creation_in_prompt":false}}),
            Some(false),
        ),
        (
            json!({"prompt_tokens_details":{"cache_creation_tokens":20,"cache_creation_in_prompt":true}}),
            Some(true),
        ),
        (
            json!({"input_tokens_details":{"cache_write_tokens":20}}),
            Some(true),
        ),
        (json!({"cache_creation_input_tokens":20}), None),
        (
            json!({"prompt_tokens_details":{"cache_creation_tokens":20}}),
            None,
        ),
        (
            json!({"prompt_tokens_details":{"cache_write_tokens":20}}),
            Some(true),
        ),
        (
            json!({"input_tokens_details":{"cache_write_tokens":20}}),
            Some(true),
        ),
        (json!({"cache_write_tokens":20}), None),
    ];
    for (usage, expected) in cases {
        assert_eq!(
            cache_creation_source(&usage).and_then(|(_, inclusive)| inclusive),
            expected
        );
    }
}

#[test]
fn test_normalize_responses_context_usage() {
    let cold = json!({"input_tokens":769,"output_tokens":1120,"total_tokens":1889,"input_tokens_details":{"cache_creation_tokens":170215,"cache_creation_in_prompt":false}});
    let result = normalize_responses_context_usage(&cold);
    assert_eq!(result["input_tokens"], 170984);
    assert_eq!(result["total_tokens"], 172104);
    assert_eq!(
        result["input_tokens_details"]["cache_creation_in_prompt"],
        true
    );

    let mixed = json!({"input_tokens":110,"output_tokens":7,"total_tokens":117,"input_tokens_details":{"cached_tokens":100,"cache_creation_tokens":20,"cache_creation_in_prompt":false}});
    let result = normalize_responses_context_usage(&mixed);
    assert_eq!(result["input_tokens"], 130);
    assert_eq!(result["total_tokens"], 137);

    let inclusive = json!({"input_tokens":130,"output_tokens":7,"total_tokens":137,"input_tokens_details":{"cache_creation_tokens":20,"cache_creation_in_prompt":true}});
    assert_eq!(normalize_responses_context_usage(&inclusive), inclusive);
}

#[test]
fn test_normalize_responses_context_usage_idempotent() {
    let original = json!({"input_tokens":110,"output_tokens":7,"total_tokens":117,"input_tokens_details":{"cached_tokens":100,"cache_creation_tokens":20,"cache_creation_in_prompt":false}});
    let once = normalize_responses_context_usage(&original);
    assert_eq!(normalize_responses_context_usage(&once), once);
}

#[test]
fn test_parse_response_usage_nested_cache_write() {
    let usage = parse_openai_usage(
        &json!({"prompt_tokens":5000,"completion_tokens":20,"input_tokens_details":{"cache_write_tokens":4800}}),
    );
    assert_eq!(usage.cache_creation_tokens, 4800);
    let flat = parse_openai_usage(
        &json!({"prompt_tokens":5000,"cache_creation_input_tokens":10,"prompt_tokens_details":{"cache_creation_tokens":4800}}),
    );
    assert_eq!(flat.cache_creation_tokens, 10);
}

#[test]
fn test_parse_responses_usage_nested_cache_write() {
    let cases = [
        (
            json!({"usage":{"input_tokens":5000,"output_tokens":20,"input_tokens_details":{"cache_creation_tokens":4800}}}),
            4800,
        ),
        (
            json!({"type":"response.completed","response":{"usage":{"input_tokens":5000,"output_tokens":20,"input_tokens_details":{"cache_creation_tokens":4800}}}}),
            4800,
        ),
        (
            json!({"usage":{"input_tokens":5000,"input_tokens_details":{"cache_write_tokens":1911}}}),
            1911,
        ),
        (json!({"usage":{"input_tokens":5000,"output_tokens":20}}), 0),
    ];
    for (body, expected) in cases {
        let parsed = parse_responses_usage(body.to_string().as_bytes());
        assert_eq!(
            parsed.map(|usage| usage.cache_creation_tokens),
            Some(expected)
        );
    }
}

#[test]
fn test_to_responses_usage_folds_cache_write_once() {
    let chat = json!({"prompt_tokens":110,"completion_tokens":7,"cache_creation_input_tokens":20,"prompt_tokens_details":{"cached_tokens":100,"cache_creation_tokens":20,"cache_creation_in_prompt":false}});
    let parsed = parse_openai_usage(&chat);
    let projected = normalize_responses_context_usage(
        &json!({"input_tokens":parsed.prompt_tokens,"output_tokens":parsed.completion_tokens,"total_tokens":parsed.total(),"input_tokens_details":{"cached_tokens":parsed.cached_tokens,"cache_creation_tokens":parsed.cache_creation_tokens,"cache_creation_in_prompt":false}}),
    );
    assert_eq!(projected["input_tokens"], 130);
    assert_eq!(projected["total_tokens"], 137);
    assert_eq!(
        projected["input_tokens_details"]["cache_creation_in_prompt"],
        true
    );
    assert_eq!(parsed.prompt_tokens, 110);
}

#[test]
fn test_to_responses_usage_keeps_inclusive_write() {
    let usage = json!({"input_tokens":130,"output_tokens":7,"total_tokens":137,"input_tokens_details":{"cache_creation_tokens":20,"cache_creation_in_prompt":true}});
    assert_eq!(normalize_responses_context_usage(&usage), usage);
}

#[test]
fn test_parse_claude_usage_nested_cache_write_fold() {
    let cases = [
        (
            json!({"input_tokens":1000,"output_tokens":50,"cache_read_input_tokens":200,"prompt_tokens_details":{"cached_tokens":200,"cache_creation_tokens":5000}}),
            6200,
        ),
        (
            json!({"input_tokens":1000,"output_tokens":50,"cache_read_input_tokens":200,"input_tokens_details":{"cached_tokens":200,"cache_write_tokens":5000}}),
            6200,
        ),
        (
            json!({"input_tokens":1000,"output_tokens":50,"cache_creation_input_tokens":5000,"cache_read_input_tokens":200}),
            6200,
        ),
    ];
    for (source, prompt) in cases {
        assert_eq!(parse_claude_usage(&source).prompt_tokens, prompt);
    }
}

#[test]
fn test_parse_responses_usage_malformed_returns_nil() {
    for input in [
        "{\"usage\":5}",
        "{\"usage\":\"abc\"}",
        "{\"usage\":{\"input_tokens\":\"abc\"}}",
        "{\"usage\":{}}",
    ] {
        assert!(parse_responses_usage(input.as_bytes()).is_none());
    }
}

#[test]
fn test_parse_responses_usage_all_zero_details() {
    let zero=parse_responses_usage(br#"{"usage":{"input_tokens":0,"output_tokens":0,"input_tokens_details":{"cached_tokens":0}}}"#).unwrap();
    assert_eq!(zero.cached_tokens, 0);
    let reasoning=parse_responses_usage(br#"{"usage":{"input_tokens":0,"output_tokens":0,"output_tokens_details":{"reasoning_tokens":7}}}"#).unwrap();
    assert_eq!(reasoning.reasoning_tokens, 7);
}

#[test]
fn test_accumulate_claude_stream_usage_nested() {
    let source = json!({"input_tokens":1000,"cache_read_input_tokens":200,"prompt_tokens_details":{"cache_creation_tokens":5000}});
    let usage = parse_claude_usage(&source);
    assert_eq!(usage.prompt_tokens, 6200);
    assert_eq!(claude_usage_to_openai(&source)["prompt_tokens"], 6200);
}
