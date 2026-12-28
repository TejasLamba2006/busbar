use busbar_translator::claude::accumulate_claude_stream_usage;

const ALIBABA_START: &[u8] = br#"{"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":120,"output_tokens":1}}}"#;
const ALIBABA_DELTA: &[u8] = br#"{"type":"message_delta","usage":{"input_tokens":20,"output_tokens":5,"cache_read_input_tokens":100,"cache_creation_input_tokens":0}}"#;

#[test]
fn test_accumulate_claude_stream_usage_alibaba_cache_pattern() {
    let usage = accumulate_claude_stream_usage(None, ALIBABA_START).unwrap();
    let usage = accumulate_claude_stream_usage(Some(usage), ALIBABA_DELTA).unwrap();
    assert_eq!(usage.prompt_tokens, 120);
    assert_eq!(usage.cached_tokens, 100);
    assert_eq!(usage.completion_tokens, 5);
    assert_eq!(usage.total(), 125);
}

#[test]
fn test_accumulate_claude_stream_usage_alibaba_cache_write() {
    let start =
        br#"{"type":"message_start","message":{"usage":{"input_tokens":80,"output_tokens":1}}}"#;
    let delta = br#"{"type":"message_delta","usage":{"input_tokens":30,"output_tokens":7,"cache_read_input_tokens":50,"cache_creation_input_tokens":10}}"#;
    let usage = accumulate_claude_stream_usage(None, start).unwrap();
    let usage = accumulate_claude_stream_usage(Some(usage), delta).unwrap();
    assert_eq!(usage.prompt_tokens, 90);
    assert_eq!(usage.cached_tokens, 50);
    assert_eq!(usage.cache_creation_tokens, 10);
    assert_eq!(usage.completion_tokens, 7);
}

#[test]
fn test_accumulate_claude_stream_usage_anthropic_split_unchanged() {
    let start = br#"{"type":"message_start","message":{"usage":{"input_tokens":100,"output_tokens":1,"cache_read_input_tokens":200,"cache_creation_input_tokens":30}}}"#;
    let delta = br#"{"type":"message_delta","usage":{"output_tokens":50}}"#;
    let usage = accumulate_claude_stream_usage(None, start).unwrap();
    let usage = accumulate_claude_stream_usage(Some(usage), delta).unwrap();
    assert_eq!(usage.prompt_tokens, 330);
    assert_eq!(usage.cached_tokens, 200);
    assert_eq!(usage.cache_creation_tokens, 30);
    assert_eq!(usage.completion_tokens, 50);
}

#[test]
fn test_accumulate_claude_stream_usage_alibaba_idempotent() {
    let usage = accumulate_claude_stream_usage(None, ALIBABA_START).unwrap();
    let usage = accumulate_claude_stream_usage(Some(usage), ALIBABA_DELTA).unwrap();
    let repeated = accumulate_claude_stream_usage(Some(usage), ALIBABA_DELTA).unwrap();
    assert_eq!(repeated, usage);
    assert_eq!(repeated.prompt_tokens, 120);
    assert_eq!(repeated.cached_tokens, 100);
}

#[test]
fn test_accumulate_claude_stream_usage_delta_parts_exceed_start_total() {
    let start =
        br#"{"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":1}}}"#;
    let delta = br#"{"type":"message_delta","usage":{"input_tokens":400,"output_tokens":5,"cache_read_input_tokens":300,"cache_creation_input_tokens":0}}"#;
    let usage = accumulate_claude_stream_usage(None, start).unwrap();
    let usage = accumulate_claude_stream_usage(Some(usage), delta).unwrap();
    assert_eq!(usage.prompt_tokens, 700);
    assert_eq!(usage.cached_tokens, 300);
    assert_eq!(usage.completion_tokens, 5);
}

#[test]
fn test_parse_response_usage_alibaba_delta() {
    use busbar_translator::claude::parse_claude_usage;
    use serde_json::Value;

    let delta: Value = serde_json::from_slice(ALIBABA_DELTA).unwrap();
    let usage = parse_claude_usage(&delta["usage"]);
    assert_eq!(usage.prompt_tokens, 120);
    assert_eq!(usage.cached_tokens, 100);
    assert_eq!(usage.completion_tokens, 5);

    let start: Value = serde_json::from_slice(ALIBABA_START).unwrap();
    assert_eq!(
        parse_claude_usage(&start["message"]["usage"]).prompt_tokens,
        120
    );
}

#[test]
fn test_accumulate_claude_stream_usage_delta_without_breakdown_keeps_total() {
    let delta = br#"{"type":"message_delta","usage":{"input_tokens":20,"output_tokens":5}}"#;
    let usage = accumulate_claude_stream_usage(None, ALIBABA_START).unwrap();
    let usage = accumulate_claude_stream_usage(Some(usage), delta).unwrap();
    assert_eq!(usage.prompt_tokens, 120);
    assert_eq!(usage.cached_tokens, 0);
    assert_eq!(usage.completion_tokens, 5);
}
