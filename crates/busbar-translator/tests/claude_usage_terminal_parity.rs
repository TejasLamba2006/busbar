use busbar_core::sse::SseEvent;
use busbar_translator::{
    StreamTranslator,
    claude::{OpenAiToClaudeStream, parse_claude_usage, translate_openai_response_to_claude},
};
use serde_json::json;

fn events_json(events: Vec<SseEvent>) -> String {
    events
        .into_iter()
        .map(|event| event.data)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn test_claude_stream_terminal_usage_after_finish() {
    let mut stream = OpenAiToClaudeStream::new().with_prompt_estimate(17);
    stream.feed(SseEvent::data(
        r#"{"id":"chatcmpl-x","choices":[{"delta":{"content":"hi"},"finish_reason":null}]}"#,
    ));
    stream.feed(SseEvent::data(
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
    ));
    let usage = stream.feed(SseEvent::data(
        r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":4}}"#,
    ));
    let output = events_json(usage);
    assert!(output.contains("message_delta"));
    assert!(output.contains("message_stop"));
    assert_eq!(stream.usage().unwrap().prompt_tokens, 10);
}

#[test]
fn test_claude_stream_terminal_usage_on_finish_chunk() {
    let mut stream = OpenAiToClaudeStream::new();
    let terminal=stream.feed(SseEvent::data(r#"{"id":"chatcmpl-x","choices":[{"delta":{"content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#));
    let output = events_json(terminal);
    assert!(output.contains("message_delta"));
    assert!(output.contains("message_stop"));
    assert_eq!(stream.usage().unwrap().completion_tokens, 2);
}

#[test]
fn test_claude_stream_terminal_estimate_fallback() {
    let mut stream = OpenAiToClaudeStream::new().with_prompt_estimate(1234);
    stream.feed(SseEvent::data(
        r#"{"id":"chatcmpl-x","choices":[{"delta":{"content":"hi"},"finish_reason":null}]}"#,
    ));
    let output = events_json(stream.finish());
    assert!(output.contains("1234"));
    assert!(output.contains("message_stop"));
}

#[test]
fn test_claude_stream_terminal_real_usage_beats_estimate() {
    let mut stream = OpenAiToClaudeStream::new().with_prompt_estimate(1234);
    stream.feed(SseEvent::data(
        r#"{"id":"chatcmpl-x","choices":[{"delta":{"content":"hi"},"finish_reason":null}]}"#,
    ));
    stream.feed(SseEvent::data(
        r#"{"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":3}}"#,
    ));
    let output = events_json(stream.finish());
    assert!(output.contains("20"));
    assert!(!output.contains("1234"));
}

#[test]
fn test_claude_stream_terminal_ensure_closed_after_deferred_finish() {
    let mut stream = OpenAiToClaudeStream::new();
    stream.feed(SseEvent::data(
        r#"{"id":"chatcmpl-x","choices":[{"delta":{"content":"hi"},"finish_reason":"stop"}]}"#,
    ));
    assert!(
        stream
            .finish()
            .iter()
            .any(|event| event.data.contains("message_stop"))
    );
}

// go: internal/translator/claude_usage_terminal_test.go::TestTranslateOpenAIToClaudeUsageCacheSplit
#[test]
fn test_translate_openai_to_claude_usage_cache_split() {
    let body = json!({"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":3},"cache_creation_input_tokens":2}});
    let output = translate_openai_response_to_claude(&body);
    assert_eq!(output["usage"]["input_tokens"], 7);
    assert_eq!(output["usage"]["cache_read_input_tokens"], 3);
    assert_eq!(output["usage"]["cache_creation_input_tokens"], 2);
}

#[test]
fn test_parse_claude_usage_cache_creation_split() {
    let usage = parse_claude_usage(
        &json!({"input_tokens":10,"output_tokens":3,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":6}}),
    );
    assert_eq!(usage.cache_creation_tokens, 10);
    assert_eq!(usage.prompt_tokens, 20);
}

#[test]
fn test_accumulate_claude_stream_usage_cache_creation_split() {
    let usage = parse_claude_usage(
        &json!({"input_tokens":10,"output_tokens":3,"cache_creation_input_tokens":8,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":4}}),
    );
    assert_eq!(usage.cache_creation_tokens, 8);
}
