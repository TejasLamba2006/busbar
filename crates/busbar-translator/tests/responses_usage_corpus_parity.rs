use busbar_translator::responses::parse_responses_usage;

#[test]
fn test_parse_responses_usage_reasoning() {
    for (body, expected) in [
        (
            r#"{"id":"resp_1","usage":{"input_tokens":100,"output_tokens":20,"total_tokens":120,"output_tokens_details":{"reasoning_tokens":12}}}"#,
            12,
        ),
        (
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":9,"output_tokens":30,"output_tokens_details":{"reasoning_tokens":25}}}}"#,
            25,
        ),
        (
            r#"{"usage":{"input_tokens":25421,"output_tokens":120,"input_tokens_details":{"cached_tokens":24320},"output_tokens_details":{"reasoning_tokens":65}}}"#,
            65,
        ),
        (
            r#"{"usage":{"input_tokens":10,"output_tokens":4,"output_tokens_details":{"reasoning_tokens":0}}}"#,
            0,
        ),
        (r#"{"usage":{"input_tokens":10,"output_tokens":4}}"#, 0),
    ] {
        let usage = parse_responses_usage(body.as_bytes()).expect("usage expected");
        assert_eq!(usage.reasoning_tokens, expected, "{body}");
    }
}

#[test]
fn test_parse_responses_usage_cached_and_reasoning() {
    let usage = parse_responses_usage(br#"{"usage":{"input_tokens":25421,"output_tokens":120,"total_tokens":25541,"input_tokens_details":{"cached_tokens":24320},"output_tokens_details":{"reasoning_tokens":65}}}"#).expect("usage expected");
    assert_eq!(usage.prompt_tokens, 25421);
    assert_eq!(usage.completion_tokens, 120);
    assert_eq!(usage.cached_tokens, 24320);
    assert_eq!(usage.reasoning_tokens, 65);
}
