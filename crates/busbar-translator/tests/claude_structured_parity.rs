use busbar_core::sse::SseEvent;
use busbar_translator::{
    StreamTranslator,
    claude::{ClaudeToOpenAiStream, carry_structured_output, translate_claude_response_to_openai},
};
use serde_json::{Value, json};

fn schema_request(response_format: Value) -> Value {
    json!({"model":"m","messages":[{"role":"user","content":"hi"}],"response_format":response_format})
}

#[test]
fn test_carry_claude_structured_output() {
    let source = schema_request(
        json!({"type":"json_schema","json_schema":{"name":"Answer","schema":{"type":"object","properties":{"answer":{"type":"string"}},"required":["answer"]}}}),
    );
    let forced = carry_structured_output(&source);
    assert_eq!(forced["tools"][0]["name"], "busbar_structured_output");
    assert_eq!(
        forced["tool_choice"],
        json!({"type":"tool","name":"busbar_structured_output"})
    );
    assert!(forced.get("response_format").is_none());

    let object = carry_structured_output(&schema_request(json!("json_object")));
    assert!(
        object["system"]
            .as_str()
            .unwrap()
            .contains("single valid JSON object")
    );

    let mut with_tools =
        schema_request(json!({"type":"json_schema","json_schema":{"schema":{"type":"object"}}}));
    with_tools["tools"] = json!([{"type":"function","function":{"name":"get_weather","parameters":{"type":"object"}}}]);
    assert!(
        carry_structured_output(&with_tools)["system"]
            .as_str()
            .unwrap()
            .contains("JSON schema")
    );

    let mut with_thinking =
        schema_request(json!({"type":"json_schema","json_schema":{"schema":{"type":"object"}}}));
    with_thinking["thinking"] = json!({"type":"enabled","budget_tokens":1024});
    assert!(
        carry_structured_output(&with_thinking)["system"]
            .as_str()
            .unwrap()
            .contains("JSON schema")
    );

    let mut collision =
        schema_request(json!({"type":"json_schema","json_schema":{"schema":{"type":"object"}}}));
    collision["tools"] =
        json!([{"name":"busbar_structured_output","input_schema":{"type":"object"}}]);
    assert!(
        carry_structured_output(&collision)["system"]
            .as_str()
            .unwrap()
            .contains("JSON schema")
    );

    let invalid = carry_structured_output(&schema_request(json!({"type":"weird_format"})));
    assert!(invalid.get("response_format").is_none());
    assert_eq!(
        carry_structured_output(&schema_request(Value::Null))["messages"],
        json!([{"role":"user","content":"hi"}])
    );
}

#[test]
fn test_carry_claude_structured_output_existing_system() {
    let mut string = schema_request(json!("json_object"));
    string["system"] = json!("be brief");
    let output = carry_structured_output(&string);
    assert!(output["system"].as_str().unwrap().contains("be brief"));
    assert!(
        output["system"]
            .as_str()
            .unwrap()
            .contains("single valid JSON object")
    );

    let mut blocks = schema_request(json!("json_object"));
    blocks["system"] = json!([{"type":"text","text":"be brief"}]);
    let output = carry_structured_output(&blocks);
    assert_eq!(output["system"].as_array().unwrap().len(), 2);
}

// go: internal/translator/claude_structured_test.go::TestTranslateClaudeResponseToOpenAI_StructuredOutputUnwrap
#[test]
fn test_translate_claude_response_to_openai_structured_output_unwrap() {
    let source = json!({"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-5",
        "content":[{"type":"tool_use","id":"toolu_1","name":"busbar_structured_output","input":{"answer":"42"}}],
        "stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":5}});
    let output = translate_claude_response_to_openai(&source);
    assert_eq!(
        output["choices"][0]["message"]["content"],
        "{\"answer\":\"42\"}"
    );
    assert!(output["choices"][0]["message"].get("tool_calls").is_none());
    assert_eq!(output["choices"][0]["finish_reason"], "stop");

    let client = json!({"id":"msg_2","type":"message","role":"assistant","model":"claude-sonnet-4-5",
        "content":[{"type":"tool_use","id":"toolu_2","name":"get_weather","input":{"city":"Yogyakarta"}}],
        "stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":5}});
    let output = translate_claude_response_to_openai(&client);
    assert_eq!(
        output["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "get_weather"
    );
    assert_eq!(output["choices"][0]["finish_reason"], "tool_calls");
}

// go: internal/translator/claude_structured_test.go::TestTranslateClaudeChunkToOpenAI_StructuredOutputUnwrap
#[test]
fn test_translate_claude_chunk_to_openai_structured_output_unwrap() {
    let mut stream = ClaudeToOpenAiStream::new();
    stream.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_1","role":"assistant","model":"claude-sonnet-4-5","usage":{"input_tokens":10,"output_tokens":0}}}"#));
    let start = stream.feed(SseEvent::data(r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"busbar_structured_output","input":{}}}"#));
    assert!(!start.iter().any(|event| event.data.contains("tool_calls")));
    assert!(
        start
            .iter()
            .any(|event| event.data.contains("\"content\":\"\""))
    );
    let delta = stream.feed(SseEvent::data(r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"answer\":42}"}}"#));
    assert!(
        delta
            .iter()
            .any(|event| event.data.contains("\"content\":\"{\\\"answer\\\":42}\""))
    );
    assert!(!delta.iter().any(|event| event.data.contains("tool_calls")));
    let finish = stream.feed(SseEvent::data(r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}"#));
    assert!(
        finish
            .iter()
            .any(|event| event.data.contains("\"finish_reason\":\"stop\""))
    );
    assert!(
        !finish
            .iter()
            .any(|event| event.data.contains("\"finish_reason\":\"tool_calls\""))
    );
}

// go: internal/translator/claude_structured_test.go::TestTranslateClaudeChunkToOpenAI_ClientToolNotUnwrapped
#[test]
fn test_translate_claude_chunk_to_openai_client_tool_not_unwrapped() {
    let mut stream = ClaudeToOpenAiStream::new();
    stream.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"msg_2","role":"assistant","model":"claude-sonnet-4-5","usage":{"input_tokens":10,"output_tokens":0}}}"#));
    let start = stream.feed(SseEvent::data(r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_2","name":"get_weather","input":{}}}"#));
    assert!(
        start
            .iter()
            .any(|event| event.data.contains("\"name\":\"get_weather\""))
    );
    let finish = stream.feed(SseEvent::data(r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}"#));
    assert!(
        finish
            .iter()
            .any(|event| event.data.contains("\"finish_reason\":\"tool_calls\""))
    );
}
