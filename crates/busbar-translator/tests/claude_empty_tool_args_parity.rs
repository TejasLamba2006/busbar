use busbar_core::sse::SseEvent;
use busbar_translator::{StreamTranslator, claude::ClaudeToOpenAiStream};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn arguments(events: Vec<SseEvent>) -> BTreeMap<u64, String> {
    let mut arguments: BTreeMap<u64, String> = BTreeMap::new();
    for event in events {
        let Ok(chunk) = serde_json::from_str::<Value>(&event.data) else {
            continue;
        };
        if let Some(calls) = chunk
            .pointer("/choices/0/delta/tool_calls")
            .and_then(Value::as_array)
        {
            for call in calls {
                let index = call["index"].as_u64().unwrap();
                arguments.entry(index).or_default().push_str(
                    call.pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
            }
        }
    }
    arguments
}

fn start_stream() -> ClaudeToOpenAiStream {
    let mut stream = ClaudeToOpenAiStream::new();
    stream.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_1","model":"claude-opus-5-5","usage":{"input_tokens":10}}}"#));
    stream
}

fn start_tool(stream: &mut ClaudeToOpenAiStream, index: u64, id: &str, name: &str) {
    stream.feed(SseEvent::data(
        json!({"type":"content_block_start","index":index,
        "content_block":{"type":"tool_use","id":id,"name":name,"input":{}}})
        .to_string(),
    ));
}

fn stop_tool(stream: &mut ClaudeToOpenAiStream, index: u64) -> Vec<SseEvent> {
    stream.feed(SseEvent::data(
        json!({"type":"content_block_stop","index":index}).to_string(),
    ))
}

#[test]
fn test_translate_claude_chunk_to_openai_empty_tool_arguments() {
    let mut empty = start_stream();
    start_tool(&mut empty, 0, "toolu_1", "ping");
    assert_eq!(
        arguments(stop_tool(&mut empty, 0))
            .get(&0)
            .map(String::as_str),
        Some("{}")
    );

    let mut populated = start_stream();
    start_tool(&mut populated, 0, "toolu_1", "read");
    let mut events = populated.feed(SseEvent::data(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}).to_string()));
    events.extend(populated.feed(SseEvent::data(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"a.txt\"}"}}).to_string())));
    events.extend(stop_tool(&mut populated, 0));
    assert_eq!(
        arguments(events).get(&0).map(String::as_str),
        Some(r#"{"path":"a.txt"}"#)
    );

    let mut mixed = start_stream();
    start_tool(&mut mixed, 0, "toolu_empty", "ping");
    start_tool(&mut mixed, 1, "toolu_filled", "read");
    let mut events = mixed.feed(SseEvent::data(json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"ok\":true}"}}).to_string()));
    events.extend(stop_tool(&mut mixed, 0));
    events.extend(stop_tool(&mut mixed, 1));
    let args = arguments(events);
    assert_eq!(args.get(&0).map(String::as_str), Some("{}"));
    assert_eq!(args.get(&1).map(String::as_str), Some(r#"{"ok":true}"#));

    let mut repeated = start_stream();
    start_tool(&mut repeated, 0, "toolu_1", "ping");
    assert_eq!(
        arguments(stop_tool(&mut repeated, 0)).get(&0).unwrap(),
        "{}"
    );
    assert!(stop_tool(&mut repeated, 0).is_empty());
}
