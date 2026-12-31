use busbar_core::sse::SseEvent;
use busbar_translator::{
    StreamTranslator,
    claude::{
        ClaudeToOpenAiStream, accumulate_claude_stream_usage, translate_claude_response_to_openai,
        translate_openai_response_to_claude,
    },
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn decode_event(event: &SseEvent) -> Value {
    serde_json::from_str(&event.data).unwrap()
}

#[test]
fn test_translate_claude_response_to_openai() {
    let source = json!({"id":"msg_xyz","model":"claude-sonnet-4-5","content":[
        {"type":"thinking","thinking":"Let me calculate."},
        {"type":"text","text":"The answer is 42."},
        {"type":"tool_use","id":"call_1","name":"echo","input":{"val":42}}
    ],"stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":2}});
    let output = translate_claude_response_to_openai(&source);
    assert_eq!(output["id"], "chatcmpl-msg_xyz");
    assert_eq!(
        output["choices"][0]["message"]["content"],
        "The answer is 42."
    );
    assert_eq!(
        output["choices"][0]["message"]["reasoning_content"],
        "Let me calculate."
    );
    assert_eq!(
        output["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "echo"
    );
    assert_eq!(output["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(output["usage"]["prompt_tokens"], 12);
}

// go: internal/translator/claude_response_test.go::TestTranslateClaudeResponseToOpenAI_Refusal
#[test]
fn test_translate_claude_response_to_openai_refusal() {
    let source = json!({"id":"msg_refusal","model":"claude-opus-5","content":[],
        "stop_reason":"refusal","usage":{"input_tokens":637,"output_tokens":0}});
    assert_eq!(
        translate_claude_response_to_openai(&source)["choices"][0]["finish_reason"],
        "content_filter"
    );
}

// go: internal/translator/claude_response_test.go::TestTranslateOpenAIToClaude_ContentFilterRoundTrip
#[test]
fn test_translate_openai_to_claude_content_filter_round_trip() {
    let source = json!({"id":"chatcmpl-x","model":"m","choices":[{"message":{"role":"assistant","content":""},"finish_reason":"content_filter"}],"usage":{"prompt_tokens":1,"completion_tokens":0,"total_tokens":1}});
    assert_eq!(
        translate_openai_response_to_claude(&source)["stop_reason"],
        "refusal"
    );
}

#[test]
fn test_translate_claude_cache_usage_idempotent() {
    let source = json!({"id":"m","model":"claude","content":[],"stop_reason":"end_turn",
        "usage":{"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":4,"cache_creation_input_tokens":3}});
    let output = translate_claude_response_to_openai(&source);
    assert_eq!(output["usage"]["prompt_tokens"], 17);
    assert_eq!(output["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
    let usage = busbar_translator::claude::parse_openai_usage(&output["usage"]);
    assert_eq!(usage.prompt_tokens, 17);
}

// go: internal/translator/claude_response_test.go::TestTranslateClaudeChunkToOpenAI
#[test]
fn test_translate_claude_chunk_to_openai() {
    let mut stream = ClaudeToOpenAiStream::new();
    let start = stream.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_123","model":"claude-sonnet-4-5","usage":{"input_tokens":15,"output_tokens":0}}}"#));
    assert!(
        start
            .iter()
            .any(|event| decode_event(event)["choices"][0]["delta"]["role"] == "assistant")
    );
    let text = stream.feed(SseEvent::data(r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello world"}}"#));
    assert!(
        text.iter()
            .any(|event| decode_event(event)["choices"][0]["delta"]["content"] == "hello world")
    );
    let thinking = stream.feed(SseEvent::data(r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"thinking deep"}}"#));
    assert!(thinking.iter().any(
        |event| decode_event(event)["choices"][0]["delta"]["reasoning_content"] == "thinking deep"
    ));
    let tool = stream.feed(SseEvent::data(r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_abc","name":"calculator","input":{}}}"#));
    assert!(tool.iter().any(
        |event| decode_event(event)["choices"][0]["delta"]["tool_calls"][0]["function"]["name"]
            == "calculator"
    ));
    let delta = stream.feed(SseEvent::data(r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"expr\":\"1+1\"}"}}"#));
    assert!(delta.iter().any(|event| event.data.contains("expr")));
    let finish = stream.feed(SseEvent::data(r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":20}}"#));
    assert!(
        finish
            .iter()
            .any(|event| decode_event(event)["choices"][0]["finish_reason"] == "stop")
    );
    assert!(
        finish
            .iter()
            .any(|event| decode_event(event)["usage"]["completion_tokens"] == 20)
    );
    assert!(
        stream
            .feed(SseEvent::data(r#"{"type":"message_stop"}"#))
            .iter()
            .any(|event| event.data == "[DONE]")
    );
}

// go: internal/translator/claude_response_test.go::TestTranslateClaudeChunkToOpenAI_Refusal
#[test]
fn test_translate_claude_chunk_to_openai_refusal() {
    let mut stream = ClaudeToOpenAiStream::new();
    stream.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_refusal","model":"claude-opus-5","content":[],"usage":{"input_tokens":637,"cache_creation_input_tokens":206779,"output_tokens":0}}}"#));
    let events = stream.feed(SseEvent::data(r#"{"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","explanation":"blocked by policy"}},"usage":{"input_tokens":637,"output_tokens":0}}"#));
    let combined = events
        .iter()
        .map(|event| event.data.as_str())
        .collect::<String>();
    assert!(combined.contains("content_filter"));
    assert!(combined.contains("blocked by policy"));
    assert!(combined.contains("prompt_tokens"));
}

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

fn start_tool(stream: &mut ClaudeToOpenAiStream, index: u64, id: &str, name: &str) {
    stream.feed(SseEvent::data(json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}).to_string()));
}

fn stop_tool(stream: &mut ClaudeToOpenAiStream, index: u64) -> Vec<SseEvent> {
    stream.feed(SseEvent::data(
        json!({"type":"content_block_stop","index":index}).to_string(),
    ))
}

// go: internal/translator/claude_empty_tool_args_test.go::TestTranslateClaudeChunkToOpenAI_EmptyToolArguments
#[test]
fn test_translate_claude_chunk_to_openai_empty_tool_arguments() {
    let mut empty = ClaudeToOpenAiStream::new();
    empty.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_1","model":"claude-opus-5-5","usage":{"input_tokens":10}}}"#));
    start_tool(&mut empty, 0, "toolu_1", "ping");
    assert_eq!(
        arguments(stop_tool(&mut empty, 0))
            .get(&0)
            .map(String::as_str),
        Some("{}")
    );

    let mut populated = ClaudeToOpenAiStream::new();
    populated.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_1","model":"claude-opus-5-5","usage":{"input_tokens":10}}}"#));
    start_tool(&mut populated, 0, "toolu_1", "read");
    let mut events = populated.feed(SseEvent::data(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}).to_string()));
    events.extend(populated.feed(SseEvent::data(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"a.txt\"}"}}).to_string())));
    events.extend(stop_tool(&mut populated, 0));
    assert_eq!(
        arguments(events).get(&0).map(String::as_str),
        Some(r#"{"path":"a.txt"}"#)
    );

    let mut mixed = ClaudeToOpenAiStream::new();
    mixed.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_1","model":"claude-opus-5-5","usage":{"input_tokens":10}}}"#));
    start_tool(&mut mixed, 0, "toolu_empty", "ping");
    start_tool(&mut mixed, 1, "toolu_filled", "read");
    let mut events = mixed.feed(SseEvent::data(json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"ok\":true}"}}).to_string()));
    events.extend(stop_tool(&mut mixed, 0));
    events.extend(stop_tool(&mut mixed, 1));
    let args = arguments(events);
    assert_eq!(args.get(&0).map(String::as_str), Some("{}"));
    assert_eq!(args.get(&1).map(String::as_str), Some(r#"{"ok":true}"#));

    let mut repeated = ClaudeToOpenAiStream::new();
    repeated.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_1","model":"claude-opus-5-5","usage":{"input_tokens":10}}}"#));
    start_tool(&mut repeated, 0, "toolu_1", "ping");
    assert_eq!(
        arguments(stop_tool(&mut repeated, 0)).get(&0).unwrap(),
        "{}"
    );
    assert!(stop_tool(&mut repeated, 0).is_empty());
}

// go: internal/translator/claude_response_test.go::TestTranslateClaudeChunkToOpenAI_ModelEcho
#[test]
fn test_translate_claude_chunk_to_openai_model_echo() {
    for (upstream, expected) in [(",\"model\":\"claude-opus-5\"", "claude-opus-5"), ("", "unknown")] {
        let mut stream = ClaudeToOpenAiStream::new();
        let source = format!(
            r#"{{"type":"message_start","message":{{"id":"msg_echo","usage":{{"input_tokens":1,"output_tokens":0}}{upstream}}}}}"#
        );
        let events = stream.feed(SseEvent::data(source));
        let first = decode_event(events.first().unwrap());
        assert_eq!(first["model"], expected);
        assert_eq!(first["id"], "chatcmpl-msg_echo");
    }
}

#[test]
fn test_accumulate_claude_stream_usage() {
    let text =
        br#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}"#;
    assert_eq!(accumulate_claude_stream_usage(None, text), None);
    let start = br#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","usage":{"input_tokens":1200,"cache_creation_input_tokens":500,"cache_read_input_tokens":45000}}}"#;
    let current = accumulate_claude_stream_usage(None, start).unwrap();
    assert_eq!(current.cached_tokens, 45000);
    assert_eq!(current.cache_creation_tokens, 500);
    assert_eq!(current.prompt_tokens, 46700);
    assert_eq!(current.completion_tokens, 0);
    let delta = br#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":85}}"#;
    let current = accumulate_claude_stream_usage(Some(current), delta).unwrap();
    assert_eq!(current.completion_tokens, 85);
    assert_eq!(current.cached_tokens, 45000);
    assert_eq!(current.prompt_tokens, 46700);
}
