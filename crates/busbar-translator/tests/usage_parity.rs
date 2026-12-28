use busbar_core::Usage;
use busbar_translator::{
    StreamTranslator,
    claude::{
        OpenAiToClaudeStream, accumulate_claude_stream_usage,
        usage::{claude_usage_to_openai, parse_claude_usage, parse_openai_usage},
    },
    gemini::{stores::NoStores, translate_gemini_response_to_openai},
};
use serde_json::json;

#[test]
fn test_parse_claude_usage() {
    let usage = parse_claude_usage(
        &json!({"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":6,"cache_creation_input_tokens":2}),
    );
    assert_eq!(usage.prompt_tokens, 18);
    assert_eq!(usage.completion_tokens, 4);
    assert_eq!(usage.cached_tokens, 6);
    assert_eq!(usage.cache_creation_tokens, 2);
}

#[test]
fn test_parse_response_usage() {
    let claude = parse_claude_usage(
        &json!({"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":6}),
    );
    assert_eq!(claude.prompt_tokens, 16);
    let openai = parse_openai_usage(
        &json!({"prompt_tokens":100,"completion_tokens":40,"prompt_tokens_details":{"cached_tokens":30}}),
    );
    assert_eq!(openai.prompt_tokens, 100);
    assert_eq!(openai.completion_tokens, 40);
    assert_eq!(openai.cached_tokens, 30);
}

#[test]
fn test_cached_tokens_compatibility_and_claude_normalization() {
    let usage =
        json!({"input_tokens":10,"cache_read_input_tokens":4,"cache_creation_input_tokens":2});
    let normalized = claude_usage_to_openai(&usage);
    assert_eq!(normalized["prompt_tokens"], 16);
    assert_eq!(normalized["prompt_tokens_details"]["cached_tokens"], 4);
    assert_eq!(parse_claude_usage(&usage).prompt_tokens, 16);
}

#[test]
fn test_parse_claude_usage_cache_creation_split() {
    let usage = parse_claude_usage(
        &json!({"input_tokens":10,"output_tokens":4,"cache_creation_input_tokens":900,"cache_creation":{"ephemeral_5m_input_tokens":400,"ephemeral_1h_input_tokens":500}}),
    );
    assert_eq!(usage.cache_creation_tokens, 900);
    let plain = parse_claude_usage(
        &json!({"input_tokens":10,"output_tokens":4,"cache_creation_input_tokens":900}),
    );
    assert_eq!(plain.cache_creation_tokens, 900);
}

#[test]
fn test_accumulate_claude_stream_usage_cache_creation_split() {
    let start = br#"{"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":0,"cache_creation_input_tokens":900,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":900}}}}"#;
    let mut usage = accumulate_claude_stream_usage(None, start).unwrap();
    assert_eq!(usage.cache_creation_tokens, 900);
    usage = accumulate_claude_stream_usage(
        Some(usage),
        br#"{"type":"message_delta","usage":{"output_tokens":12}}"#,
    )
    .unwrap();
    assert_eq!(usage.completion_tokens, 12);
    assert_eq!(usage.cache_creation_tokens, 900);
}

#[test]
fn test_context_usage() {
    let mut captured = None;
    assert!(captured.is_none());
    captured = Some(Usage {
        prompt_tokens: 10,
        completion_tokens: 20,
        ..Usage::default()
    });
    let usage = captured.take().unwrap();
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 20);
    assert!(captured.is_none());
}

#[test]
fn test_get_and_clear_last_usage() {
    let mut last_usage: Option<Usage> = None;
    assert!(last_usage.take().is_none());
    last_usage = Some(Usage {
        prompt_tokens: 10,
        completion_tokens: 20,
        cached_tokens: 5,
        ..Usage::default()
    });
    let usage = last_usage.take().unwrap();
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 20);
    assert_eq!(usage.cached_tokens, 5);
    assert!(last_usage.take().is_none());
}

#[test]
fn test_get_stream_usage() {
    let mut stream = OpenAiToClaudeStream::new();
    let _ = stream.feed(busbar_core::sse::SseEvent::data(r#"{"id":"usage-test","model":"gpt-4o","choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":3}}"#));
    assert_eq!(stream.usage().unwrap().prompt_tokens, 5);
    assert_eq!(stream.usage().unwrap().completion_tokens, 3);
}

#[test]
fn test_translate_gemini_response_to_open_ai_cached_tokens() {
    let (output, usage) = translate_gemini_response_to_openai(&json!({
        "candidates":[{"content":{"parts":[{"text":"hi"}]}}],
        "usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":5,"cachedContentToken":90}
    }), &NoStores).unwrap();
    assert_eq!(usage.cached_tokens, 90);
    assert_eq!(output["usage"]["cached_tokens"], 90);
}
