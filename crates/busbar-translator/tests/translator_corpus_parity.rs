use busbar_core::sse::SseEvent;
use busbar_translator::{
    StreamTranslator,
    claude::{OpenAiToClaudeStream, translate_claude_to_openai_request},
};
use serde_json::{Value, json};

fn events_to_json(events: Vec<SseEvent>) -> Vec<Value> {
    events
        .into_iter()
        .filter_map(|event| serde_json::from_str(&event.data).ok())
        .collect()
}

#[test]
fn test_translate_claude_to_open_ai() {
    let translated = translate_claude_to_openai_request(&json!({
        "model":"claude-3-5-sonnet", "system":"System instructions", "temperature":0.7, "max_tokens":1000,
        "messages":[{"role":"user","content":"hello"}],
    }));
    assert_eq!(translated["model"], "claude-3-5-sonnet");
    assert_eq!(translated["temperature"], 0.7);
    assert_eq!(translated["max_tokens"], 1000);
    assert_eq!(translated["messages"][0]["role"], "system");
    assert_eq!(translated["messages"][0]["content"], "System instructions");
    assert_eq!(translated["messages"][1]["role"], "user");
    assert_eq!(translated["messages"][1]["content"], "hello");

    let array_system = translate_claude_to_openai_request(
        &json!({"messages":[{"role":"user","content":"hello"}],"system":[{"type":"text","text":"part 1"},{"type":"text","text":"part 2"}]}),
    );
    assert_eq!(array_system["messages"][0]["content"], "part 1\npart 2");
}

#[test]
fn test_translate_open_ai_to_claude_stream() {
    let mut stream = OpenAiToClaudeStream::new();
    let events = events_to_json(stream.feed(SseEvent::data(r#"{"id":"chatcmpl-test","model":"gpt-4o","choices":[{"index":0,"delta":{"content":"hello"},"finish_reason":null}]}"#)));
    assert!(events.iter().any(|event| event["type"] == "message_start"));
    assert!(
        events.iter().any(
            |event| event["type"] == "content_block_delta" && event["delta"]["text"] == "hello"
        )
    );

    let calls = events_to_json({
        let mut stream = OpenAiToClaudeStream::new();
        let mut events = stream.feed(SseEvent::data(r#"{"id":"chatcmpl-call","model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"lookup","arguments":"{\"q\":"}}]},"finish_reason":null}]}"#));
        events.extend(stream.feed(SseEvent::data(r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"x\"}"}}]},"finish_reason":"tool_calls"}]}"#)));
        events
    });
    let input_json = calls
        .iter()
        .find(|event| event["delta"]["type"] == "input_json_delta")
        .unwrap();
    assert_eq!(input_json["delta"]["partial_json"], r#"{"q":"x"}"#);
}
