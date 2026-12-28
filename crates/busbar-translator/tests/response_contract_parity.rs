use busbar_core::sse::SseEvent;
use busbar_translator::{
    StreamTranslator,
    claude::{OpenAiToClaudeStream, translate_openai_response_to_claude},
};
use serde_json::{Value, json};

fn json_events(events: Vec<SseEvent>) -> Vec<Value> {
    events
        .into_iter()
        .filter_map(|event| serde_json::from_str(&event.data).ok())
        .collect()
}

#[test]
fn test_extract_reasoning_text() {
    let translated = busbar_translator::claude::translate_openai_response_to_claude(
        &json!({"id":"x","choices":[{"message":{"reasoning_content":"think","reasoning":"old","content":"answer"},"finish_reason":"stop"}]}),
    );
    assert_eq!(translated["content"][0]["type"], "thinking");
    assert_eq!(translated["content"][0]["thinking"], "think");
}

#[test]
fn test_format_sse() {
    let mut stream = OpenAiToClaudeStream::new();
    let events = stream.feed(SseEvent::data(
        r#"{"id":"x","model":"m","choices":[{"delta":{"content":"hello"},"finish_reason":null}]}"#,
    ));
    let frame = events
        .iter()
        .find(|event| event.data.contains("hello"))
        .unwrap();
    assert_eq!(frame.event.as_deref(), Some("content_block_delta"));
    assert!(frame.data.contains("hello"));
}

// go: internal/translator/response_test.go::TestTranslateOpenAIToClaudeStream_EdgeCases
#[test]
fn test_translate_openai_to_claude_stream_edge_cases() {
    let mut stream = OpenAiToClaudeStream::new();
    assert!(stream.feed(SseEvent::data(" ")).is_empty());
    let first=stream.feed(SseEvent::data(r#"{"id":"raw-json","model":"gpt-4o","choices":[{"delta":{"content":"raw"},"finish_reason":null}]}"#));
    assert!(
        json_events(first)
            .iter()
            .any(|event| event["type"] == "message_start")
    );
    let malformed = stream.feed(SseEvent::data("{invalid}"));
    assert!(malformed.is_empty());
}

#[test]
fn test_translate_openai_to_claude() {
    let output = translate_openai_response_to_claude(
        &json!({"id":"chatcmpl-123","model":"gpt-4o","choices":[{"message":{"role":"assistant","content":"Hello!"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}),
    );
    assert_eq!(output["type"], "message");
    assert_eq!(output["content"][0]["text"], "Hello!");
    assert_eq!(output["stop_reason"], "end_turn");
    assert_eq!(output["usage"]["input_tokens"], 10);
}

// go: internal/translator/response_test.go::TestTranslateOpenAIToClaudeStream_Defaults
#[test]
fn test_translate_openai_to_claude_stream_defaults() {
    let mut stream = OpenAiToClaudeStream::new();
    let start = stream.feed(SseEvent::data(
        r#"{"choices":[{"delta":{"content":"hi"},"finish_reason":null}]}"#,
    ));
    let output = json_events(start);
    let message = output
        .iter()
        .find(|event| event["type"] == "message_start")
        .unwrap();
    assert!(message.pointer("/message/model").is_some());
}

// go: internal/translator/response_test.go::TestTranslateOpenAIToClaude_CompletionTokensDetails
#[test]
fn test_translate_openai_to_claude_completion_tokens_details() {
    let output = translate_openai_response_to_claude(
        &json!({"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"completion_tokens_details":{"reasoning_tokens":2}}}),
    );
    assert_eq!(output["content"][0]["text"], "ok");
    assert_eq!(output["usage"]["output_tokens"], 5);
}

#[test]
fn test_ensure_stream_closed_does_not_reemit_flushed_tools() {
    let mut stream = OpenAiToClaudeStream::new();
    stream.feed(SseEvent::data(r#"{"id":"x","model":"m","choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read","arguments":"{}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":2,"completion_tokens":3}}"#));
    let serialized = stream
        .finish()
        .iter()
        .map(|event| event.data.as_str())
        .collect::<String>();
    assert_eq!(serialized.matches("tool_use").count(), 0);
}

#[test]
fn test_ensure_stream_closed_emits_tools_once_when_no_finish() {
    let mut stream = OpenAiToClaudeStream::new();
    let first = stream.feed(SseEvent::data(r#"{"id":"x","model":"m","choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read","arguments":"{}"}}]},"finish_reason":null}]}"#));
    assert_eq!(
        json_events(first)
            .iter()
            .filter(|event| event["type"] == "content_block_start")
            .count(),
        1
    );
    let finish = stream.finish();
    assert!(
        json_events(finish)
            .iter()
            .any(|event| event["type"] == "message_stop")
    );
    assert!(stream.finish().is_empty());
}

// go: internal/translator/response_test.go::TestTranslateOpenAIToClaudeStream_CompletionTokensDetails
#[test]
fn test_translate_openai_to_claude_stream_completion_tokens_details() {
    let mut stream = OpenAiToClaudeStream::new();
    let first = stream.feed(SseEvent::data(
        r#"{"id":"x","model":"m","choices":[{"delta":{"content":"ok"},"finish_reason":null}]}"#,
    ));
    assert!(!first.is_empty());
    let finish = stream.feed(SseEvent::data(
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
    ));
    assert!(!finish.is_empty());
    let usage=stream.feed(SseEvent::data(r#"{"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":4,"completion_tokens_details":{"reasoning_tokens":2}}}"#));
    assert!(
        json_events(usage)
            .iter()
            .any(|event| event["type"] == "message_delta")
    );
    assert_eq!(stream.usage().unwrap().reasoning_tokens, 2);
}
