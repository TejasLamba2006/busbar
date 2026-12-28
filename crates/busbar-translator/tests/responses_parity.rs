use busbar_core::sse::SseEvent;
use busbar_translator::{
    StreamTranslator,
    responses::{
        ResponsesTranslator, chat_response_to_responses, parse_responses_usage,
        responses_to_chat_request,
    },
};
use serde_json::{Value, json};

fn translated(body: &str) -> Value {
    let result = responses_to_chat_request(body.as_bytes()).unwrap();
    assert!(result.converted);
    serde_json::from_slice(&result.body).unwrap()
}

#[test]
fn responses_request_input_items_and_metadata_translate_to_chat() {
    let body = translated(
        r#"{"input":"hello","instructions":"be concise","include":["reasoning.encrypted_content"],"store":false,"prompt_cache_key":"key","client_metadata":{"x":1},"max_output_tokens":512,"reasoning":{"effort":"high"},"tools":[{"type":"function","name":"lookup","parameters":{"type":"object"}}]}"#,
    );
    assert_eq!(
        body["messages"][0],
        json!({"role":"system","content":"be concise"})
    );
    assert_eq!(body["messages"][1]["role"], "user");
    assert_eq!(body["messages"][1]["content"][0]["text"], "hello");
    assert_eq!(body["max_tokens"], 512);
    assert_eq!(body["reasoning_effort"], "high");
    for field in [
        "input",
        "instructions",
        "include",
        "store",
        "prompt_cache_key",
        "client_metadata",
        "max_output_tokens",
        "reasoning",
    ] {
        assert!(body.get(field).is_none(), "{field} leaked");
    }
    assert_eq!(body["tools"][0]["function"]["name"], "lookup");
    let body = translated(
        r#"{"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"inspect"},{"type":"input_image","image_url":"https://x.test/i.png"}]},{"type":"function_call","call_id":"c1","name":"lookup","arguments":"{\"q\":1}"},{"type":"function_call_output","call_id":"c1","output":{"ok":true}}]}"#,
    );
    assert_eq!(body["messages"][0]["content"][0]["text"], "inspect");
    assert_eq!(body["messages"][1]["tool_calls"][0]["id"], "c1");
    assert_eq!(body["messages"][2]["role"], "tool");
    assert_eq!(body["messages"][2]["content"], "{\"ok\":true}");
}

#[test]
fn responses_tools_namespace_allowed_custom_and_fail_closed_rules() {
    let body = translated(
        r#"{"input":"hi","tools":[{"type":"namespace","name":"mcp__node_repl","tools":[{"type":"function","name":"js","parameters":{"type":"object"}}]},{"type":"function","name":"get_weather","parameters":{"type":"object"}},{"type":"function","name":"delete_db","parameters":{"type":"object"}}],"tool_choice":{"type":"allowed_tools","mode":"required","tools":[{"type":"function","name":"mcp__node_repl.js"},{"type":"function","name":"get_weather"}]}}"#,
    );
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    assert_eq!(body["tools"][0]["function"]["name"], "get_weather");
    assert_eq!(body["tool_choice"], "required");
    let tolerant = translated(
        r#"{"input":"hi","tools":[{"type":"function","name":"f","parameters":{"type":"object"}}],"tool_choice":{"type":"function","function":{"name":"functions.f"}}}"#,
    );
    assert_eq!(tolerant["tool_choice"]["function"]["name"], "functions.f");
    assert!(
        responses_to_chat_request(br#"{"input":[{"type":"message","content":"missing role"}]}"#)
            .is_err()
    );
    let custom = responses_to_chat_request(br#"{"input":[{"type":"custom_tool_call","call_id":"c1","name":"exec","input":"ls"}],"tools":[{"type":"custom","name":"exec","description":"run","format":{"syntax":"js","definition":"// js"}}]}"#).unwrap();
    assert_eq!(custom.custom_tool_names, ["exec"]);
    let custom: Value = serde_json::from_slice(&custom.body).unwrap();
    assert_eq!(
        custom["messages"][0]["tool_calls"][0]["function"]["arguments"],
        r#"{"input":"ls"}"#
    );
    assert_eq!(
        custom["tools"][0]["function"]["description"],
        "run\n\njs\n// js"
    );
}

#[test]
fn responses_namespace_unpacks_each_declaration_and_strips_functions_prefix() {
    let body = translated(
        r#"{"input":"hi","tools":[{"type":"namespace","name":"my_namespace","tools":[{"type":"function","function":{"name":"sub_func_1","parameters":{"type":"object"}}},{"name":"sub_func_2","parameters":{"type":"object"}}]}]}"#,
    );
    assert_eq!(body["tools"].as_array().unwrap().len(), 2);
    let body = translated(
        r#"{"input":[{"type":"function_call","call_id":"call_1","name":"functions.my_custom_tool","arguments":"{}"}]}"#,
    );
    assert_eq!(
        body["messages"][0]["tool_calls"][0]["function"]["name"],
        "my_custom_tool"
    );
}

#[test]
fn chat_response_converts_content_tools_usage_and_rejects_invalid_json() {
    let response: Value = serde_json::from_slice(&chat_response_to_responses(br#"{"id":"chatcmpl-x","model":"m","choices":[{"message":{"role":"assistant","content":"Hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":5,"total_tokens":17}}"#).unwrap()).unwrap();
    assert_eq!(response["object"], "response");
    assert_eq!(response["status"], "completed");
    assert_eq!(response["output"][0]["content"][0]["text"], "Hello");
    assert_eq!(response["usage"]["input_tokens"], 12);
    assert_eq!(response["usage"]["output_tokens"], 5);
    assert!(chat_response_to_responses(b"not json").is_err());
    let response: Value = serde_json::from_slice(&chat_response_to_responses(br#"{"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"exec","arguments":"{\"cmd\":\"ls\"}"}}]}}]}"#).unwrap()).unwrap();
    assert_eq!(response["output"][0]["type"], "function_call");
    assert_eq!(response["output"][0]["call_id"], "c1");
    assert_eq!(response["output"][0]["name"], "exec");
}

#[test]
fn responses_usage_parses_cached_reasoning_and_stream_finishes_once() {
    let usage = parse_responses_usage(br#"{"usage":{"input_tokens":10,"output_tokens":4,"total_tokens":14,"input_tokens_details":{"cached_tokens":3},"output_tokens_details":{"reasoning_tokens":2}}}"#).unwrap();
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 4);
    let mut translator = ResponsesTranslator::new("m", false);
    let first = translator.feed(SseEvent::data(
        r#"{"id":"x","choices":[{"index":0,"delta":{"content":"hi"}}]}"#,
    ));
    assert!(!first.is_empty());
    let terminal = translator.feed(SseEvent::data(
        r#"{"id":"x","choices":[{"index":0,"delta":{},"finish_reason":"length"}]}"#,
    ));
    let terminal = translator
        .finish()
        .into_iter()
        .chain(terminal)
        .collect::<Vec<_>>();
    let terminals = terminal
        .iter()
        .filter_map(|event| serde_json::from_str::<Value>(&event.data).ok())
        .filter(|event| {
            event["type"] == "response.incomplete" || event["type"] == "response.completed"
        })
        .collect::<Vec<_>>();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["type"], "response.incomplete");
    assert_eq!(
        terminals[0]["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );
}
