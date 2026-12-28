//! internal/handlers/chat/parity_forced_sse_test.go.

use serde_json::{Value, json};

use crate::forced_sse::sse_to_chat_json;

fn data(payload: &Value) -> String {
    format!("data: {payload}\n\n")
}

fn tool_chunk(index: i64, id: &str, name: &str, arguments: &str) -> Value {
    let mut call = json!({"index": index});
    if !id.is_empty() {
        call["id"] = json!(id);
    }
    let mut function = serde_json::Map::new();
    if !name.is_empty() {
        function.insert("name".into(), json!(name));
    }
    if !arguments.is_empty() {
        function.insert("arguments".into(), json!(arguments));
    }
    call["function"] = Value::Object(function);
    json!({"choices": [{"delta": {"tool_calls": [call]}}]})
}

fn fold(raw: &str) -> Value {
    sse_to_chat_json(raw.as_bytes()).expect("fold failed")
}

fn tool_calls(folded: &Value) -> &Vec<Value> {
    assert_eq!(folded["choices"].as_array().map(Vec::len), Some(1));
    folded["choices"][0]["message"]["tool_calls"]
        .as_array()
        .expect("missing tool calls")
}

fn arguments(call: &Value) -> Value {
    serde_json::from_str(call["function"]["arguments"].as_str().unwrap()).expect("arguments json")
}

#[test]
fn repeated_argument_delta() {
    // go: internal/handlers/chat/parity_forced_sse_test.go::TestParityRepeatedArgumentDelta
    let mut raw = String::new();
    for part in [r#"{"value":""#, "abc", "abc", r#""}"#] {
        raw += &data(&tool_chunk(0, "call-1", "", part));
    }
    raw += "data: [DONE]\n\n";
    let folded = fold(&raw);
    let calls = tool_calls(&folded);
    assert_eq!(calls.len(), 1, "missing tool call");
    assert_eq!(arguments(&calls[0])["value"], "abcabc");
}

#[test]
fn escaped_json_argument_delta() {
    // go: internal/handlers/chat/parity_forced_sse_test.go::TestParityEscapedJSONArgumentDelta
    let mut raw = String::new();
    for part in [
        r#"{"cmd":""#,
        r#"echo \"hello\""#,
        r#" && echo \"hello\""#,
        r"\nexit 0",
        r#""}"#,
    ] {
        raw += &data(&tool_chunk(0, "call-escaped", "", part));
    }
    raw += "data: [DONE]\n\n";
    let folded = fold(&raw);
    let calls = tool_calls(&folded);
    assert_eq!(calls.len(), 1);
    assert_eq!(arguments(&calls[0])["cmd"], "echo \"hello\" && echo \"hello\"\nexit 0");
}

#[test]
fn interleaved_tool_indices() {
    // go: internal/handlers/chat/parity_forced_sse_test.go::TestParityInterleavedToolIndices
    let chunks = [
        (0, "call-0", "search", r#"{"query":""#),
        (1, "call-1", "calc", r#"{"expr":""#),
        (0, "", "", "dup"),
        (0, "", "", "dup"),
        (1, "", "", "100"),
        (1, "", "", "100"),
        (0, "", "", r#""}"#),
        (1, "", "", r#""}"#),
    ];
    let mut raw = String::new();
    for (index, id, name, argument) in chunks {
        raw += &data(&tool_chunk(index, id, name, argument));
    }
    raw += "data: [DONE]\n\n";
    let folded = fold(&raw);
    let calls = tool_calls(&folded);
    assert_eq!(calls.len(), 2, "expected 2 tool calls");
    assert_eq!((calls[0]["id"].as_str(), calls[0]["function"]["name"].as_str()), (Some("call-0"), Some("search")));
    assert_eq!(arguments(&calls[0])["query"], "dupdup");
    assert_eq!((calls[1]["id"].as_str(), calls[1]["function"]["name"].as_str()), (Some("call-1"), Some("calc")));
    assert_eq!(arguments(&calls[1])["expr"], "100100");
}

#[test]
fn forced_sse_error_is_not_an_empty_answer() {
    // go: internal/handlers/chat/parity_forced_sse_test.go::TestParityForcedSSEErrorIsNotAnEmptyAnswer
    for frame in [
        r#"{"error":{"status":429,"message":"rate limited"}}"#,
        r#"{"error":{"status":502,"message":"bad gateway"}}"#,
        r#"{"error":{"message":"no status given"}}"#,
    ] {
        let raw = format!("data: {frame}\n\ndata: [DONE]\n\n");
        let folded = sse_to_chat_json(raw.as_bytes()).expect("the error frame must still produce a body");
        let body = serde_json::to_vec(&folded).unwrap();
        assert!(
            crate::completion::empty_upstream_error(&body).is_some(),
            "empty_upstream_error({folded}) = None; the bridge would answer 200"
        );
    }
}

#[test]
fn forced_sse_keeps_the_terminal_finish_reason() {
    // go: internal/handlers/chat/parity_forced_sse_test.go::TestParityForcedSSEKeepsTerminalFinishReason
    for (name, trail) in [
        ("trailing empty string", r#"{"choices":[{"index":0,"delta":{},"finish_reason":""}]}"#),
        ("trailing whitespace", r#"{"choices":[{"index":0,"delta":{},"finish_reason":"   "}]}"#),
        ("trailing null", r#"{"choices":[{"index":0,"delta":{},"finish_reason":null}]}"#),
        ("trailing absent", r#"{"choices":[{"index":0,"delta":{}}]}"#),
        ("trailing usage-only chunk", r#"{"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":2}}"#),
    ] {
        let raw = format!(
            "data: {{\"id\":\"chatcmpl-1\",\"model\":\"m\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"hi\"}}}}]}}\n\n\
             data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
             data: {trail}\n\ndata: [DONE]\n\n"
        );
        let folded = fold(&raw);
        assert_eq!(folded["choices"].as_array().map(Vec::len), Some(1), "{name}");
        assert_eq!(folded["choices"][0]["finish_reason"], "tool_calls", "{name}");
    }
}

#[test]
fn a_missing_finish_reason_defaults_to_stop() {
    // go: internal/handlers/chat/parity_forced_sse_test.go::TestParityForcedSSEMissingFinishReasonDefaultsToStop
    let raw = "data: {\"id\":\"chatcmpl-1\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n\
               data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":null}]}\n\n\
               data: [DONE]\n\n";
    let folded = fold(raw);
    assert_eq!(folded["choices"].as_array().map(Vec::len), Some(1));
    assert_eq!(folded["choices"][0]["finish_reason"], "stop");
}
