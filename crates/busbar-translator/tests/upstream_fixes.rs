//! Regressions for defects found upstream (9router / 9router-go), driven by the frames real
//! clients and upstreams send.

use std::collections::HashMap;

use busbar_core::sse::SseEvent;
use busbar_translator::StreamTranslator;
use busbar_translator::claude::{
    OpenAiToClaudeStream, translate_openai_response_to_claude, translate_openai_response_to_claude_for,
};
use busbar_translator::gemini::{
    GeminiContext, GeminiStreamState, ProviderCaps, ProviderThinkingPlanner, stores::NoStores,
    translate_gemini_chunk_to_openai, translate_gemini_response_to_openai,
    translate_openai_to_gemini,
};
use busbar_translator::responses::ResponsesTranslator;
use busbar_translator::shared::sanitize::own_schema_tools;
use serde_json::{Value, json};

fn run(stream: &mut dyn StreamTranslator, chunks: &[Value]) -> Vec<Value> {
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(stream.feed(SseEvent::data(chunk.to_string())));
    }
    events.extend(stream.feed(SseEvent::data("[DONE]")));
    events.extend(stream.finish());
    events
        .iter()
        .filter_map(|event| serde_json::from_str(&event.data).ok())
        .collect()
}

fn delta(delta: Value, finish: Option<&str>) -> Value {
    json!({"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
}

fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|event| event["type"] == kind).collect()
}

/// llama.cpp / new-api: no `id` on any tool-call delta, and the turn ends with `stop`.
fn idless_tool_turn() -> [Value; 3] {
    [
        delta(json!({"tool_calls":[{"index":0,"function":{"name":"lookup"}}]}), None),
        delta(json!({"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"a\"}"}}]}), None),
        delta(json!({}), Some("stop")),
    ]
}

#[test]
fn claude_client_gets_an_id_less_tool_call_once_and_is_told_to_run_it() {
    let events = run(&mut OpenAiToClaudeStream::new(), &idless_tool_turn());
    let start = of_type(&events, "content_block_start")[0];
    assert_eq!(start["content_block"]["name"], "lookup");
    assert!(!start["content_block"]["id"].as_str().unwrap().is_empty());
    let deltas = of_type(&events, "content_block_delta");
    assert_eq!(deltas.len(), 1, "arguments sent once: {events:?}");
    assert_eq!(deltas[0]["delta"]["partial_json"], "{\"path\":\"a\"}");
    assert_eq!(of_type(&events, "content_block_stop").len(), 1);
    assert_eq!(of_type(&events, "message_delta")[0]["delta"]["stop_reason"], "tool_use");
}

#[test]
fn a_provider_that_repeats_id_and_name_keeps_every_argument_fragment() {
    let call = |args: &str| {
        delta(json!({"tool_calls":[{"index":0,"id":"call_1","function":{"name":"run","arguments":args}}]}), None)
    };
    let events = run(
        &mut OpenAiToClaudeStream::new(),
        &[call("{\"a\":"), call("1}"), delta(json!({}), Some("tool_calls"))],
    );
    assert_eq!(of_type(&events, "content_block_delta")[0]["delta"]["partial_json"], "{\"a\":1}");
}

#[test]
fn claude_reply_with_a_tool_call_and_stop_reports_tool_use() {
    let reply = json!({"id":"chatcmpl-1","model":"m","choices":[{"index":0,"finish_reason":"stop","message":{
        "role":"assistant","content":null,
        "tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{}"}}]}}]});
    assert_eq!(translate_openai_response_to_claude(&reply)["stop_reason"], "tool_use");
}

#[test]
fn responses_client_gets_an_id_less_tool_call() {
    let events = run(&mut ResponsesTranslator::new("m", false), &idless_tool_turn());
    let done = of_type(&events, "response.output_item.done")[0];
    assert_eq!(done["item"]["name"], "lookup");
    assert_eq!(done["item"]["arguments"], "{\"path\":\"a\"}");
    let added = of_type(&events, "response.output_item.added")[0];
    assert_eq!(added["item"]["call_id"], done["item"]["call_id"]);
}

#[test]
fn responses_output_items_never_share_an_index() {
    let events = run(
        &mut ResponsesTranslator::new("m", false),
        &[
            delta(json!({"reasoning_content":"think"}), None),
            delta(json!({"content":"Let me look."}), None),
            delta(json!({"tool_calls":[{"index":0,"id":"c1","function":{"name":"a","arguments":"{}"}}]}), None),
            delta(json!({"tool_calls":[{"index":1,"id":"c2","function":{"name":"b","arguments":"{}"}}]}), None),
            delta(json!({"content":"Done."}), None),
            delta(json!({}), Some("tool_calls")),
        ],
    );
    let added: Vec<u64> = of_type(&events, "response.output_item.added")
        .iter()
        .map(|event| event["output_index"].as_u64().unwrap())
        .collect();
    assert_eq!(added, [0, 1, 2, 3, 4]);
    let output = of_type(&events, "response.completed")[0]["response"]["output"].clone();
    let kinds: Vec<&str> = output.as_array().unwrap().iter().map(|item| item["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["reasoning", "message", "function_call", "function_call", "message"]);
}

fn gemini_request(body: Value) -> Value {
    let context = GeminiContext {
        stores: &NoStores,
        caps: &ProviderCaps,
        thinking: &ProviderThinkingPlanner,
        session_id: "s",
        api_key_id: "k",
    };
    translate_openai_to_gemini(&body, &context).unwrap()
}

#[test]
fn gemini_gets_stop_sequences_and_non_zero_penalties() {
    let messages = json!([{"role":"user","content":"hi"}]);
    let request = gemini_request(json!({"model":"gemini-2.5-flash","messages":messages,
        "stop":"END","frequency_penalty":0.5,"presence_penalty":0}));
    let config = &request["generationConfig"];
    assert_eq!(config["stopSequences"], json!(["END"]));
    assert_eq!(config["frequencyPenalty"], 0.5);
    assert!(config.get("presencePenalty").is_none(), "the zero default is left out");
    let request = gemini_request(json!({"model":"gemini-2.5-flash","messages":messages,
        "stop":["a","b","c","d","e","f"]}));
    assert_eq!(request["generationConfig"]["stopSequences"], json!(["a","b","c","d","e"]));
}

fn claude_request(tool: &str, properties: Value) -> Value {
    json!({"tools":[{"name":tool,"input_schema":{"type":"object","properties":properties}}]})
}

/// The input a client that sent `request` gets for one tool call in a complete answer.
fn answered_input(request: &Value, tool: &str, arguments: &str) -> Value {
    let reply = json!({"id":"chatcmpl-1","model":"m","choices":[{"index":0,"finish_reason":"tool_calls","message":{
        "role":"assistant","content":null,
        "tool_calls":[{"id":"call_1","type":"function","function":{"name":tool,"arguments":arguments}}]}}]});
    translate_openai_response_to_claude_for(&reply, &own_schema_tools(request))["content"][0]["input"].clone()
}

#[test]
fn a_client_that_declares_path_gets_path_back() {
    let request = claude_request("write_file", json!({"path":{"type":"string"},"content":{"type":"string"}}));
    let arguments = r#"{"path": "a.txt", "content": "hi"}"#;
    assert_eq!(answered_input(&request, "write_file", arguments), json!({"path":"a.txt","content":"hi"}));

    let events = run(
        &mut OpenAiToClaudeStream::new().with_own_schema_tools(own_schema_tools(&request)),
        &[
            delta(json!({"tool_calls":[{"index":0,"id":"call_1","function":{"name":"write_file","arguments":arguments}}]}), None),
            delta(json!({}), Some("tool_calls")),
        ],
    );
    assert_eq!(of_type(&events, "content_block_delta")[0]["delta"]["partial_json"], arguments);
}

#[test]
fn claude_codes_read_is_still_repaired() {
    let request = claude_request("Read", json!({"file_path":{"type":"string"},"pages":{"type":"string"}}));
    let input = answered_input(&request, "Read", r#"{"path":"a.txt","pages":""}"#);
    assert_eq!(input, json!({"file_path":"a.txt"}));
}

#[test]
fn a_declared_search_tool_without_query_gets_none_added() {
    let request = claude_request("search_files", json!({"pattern":{"type":"string"}}));
    let input = answered_input(&request, "search_files", r#"{"pattern":"*.rs"}"#);
    assert_eq!(input, json!({"pattern":"*.rs"}));
}

#[test]
fn a_blocked_gemini_prompt_is_a_content_filter_answer() {
    let blocked = json!({"promptFeedback":{"blockReason":"PROHIBITED_CONTENT"},
        "usageMetadata":{"promptTokenCount":7,"totalTokenCount":7}});
    let (reply, usage) = translate_gemini_response_to_openai(&blocked, &NoStores).unwrap();
    assert_eq!(reply["choices"][0]["finish_reason"], "content_filter");
    assert_eq!(usage.prompt_tokens, 7);
    let events = translate_gemini_chunk_to_openai(&blocked, &mut GeminiStreamState::default(), &NoStores);
    let finishes: Vec<Value> = events
        .iter()
        .map(|event| serde_json::from_str::<Value>(&event.data).unwrap()["choices"][0]["finish_reason"].clone())
        .collect();
    assert_eq!(finishes.last().unwrap(), "content_filter", "{finishes:?}");
}

#[test]
fn tool_names_are_restored_in_a_json_reply_that_holds_a_data_uri() {
    let reply = br#"{"content":[{"type":"text","text":"data:image/png;base64,AA"},{"type":"tool_use","name":"read_ide"}]}"#;
    let names = HashMap::from([("read_ide".to_owned(), "read".to_owned())]);
    let restored = busbar_translator::shared::fingerprint::restore_tool_names_in_payload(reply, &names);
    let restored: Value = serde_json::from_slice(&restored).unwrap();
    assert_eq!(restored["content"][1]["name"], "read");
}
