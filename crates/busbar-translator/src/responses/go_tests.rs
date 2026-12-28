//! Go `responses_test.go`, `responses_incomplete_test.go`, `responses_json_test.go` and
//! `responses_allowed_tools_test.go` ports.

use super::{
    ResponsesTranslator, chat_response_to_responses, format_responses_failed_sse,
    format_responses_sse, responses_to_chat_request, state::CompletedItems, toolcall::custom_input,
};
use crate::StreamTranslator;
use busbar_core::sse::SseEvent;
use serde_json::{Value, json};

fn state() -> ResponsesTranslator {
    ResponsesTranslator::new("test-model", true)
}

fn chunk(stream: &mut ResponsesTranslator, value: Value) -> Vec<SseEvent> {
    stream.feed(SseEvent::data(value.to_string()))
}

fn tool_chunk(index: u64, id: Option<&str>, name: Option<&str>, args: &str) -> Value {
    let mut call = json!({"index": index, "function": {"arguments": args}});
    if let Some(id) = id {
        call["id"] = json!(id);
    }
    if let Some(name) = name {
        call["function"]["name"] = json!(name);
    }
    json!({"choices": [{"delta": {"tool_calls": [call]}}]})
}

fn finish_chunk(reason: &str) -> Value {
    json!({"choices": [{"delta": {}, "finish_reason": reason}]})
}

fn find(events: &[SseEvent], name: &str) -> Value {
    events
        .iter()
        .find(|e| e.event.as_deref() == Some(name))
        .map(|e| serde_json::from_str(&e.data).expect("event json"))
        .unwrap_or_else(|| panic!("event {name} not found"))
}

fn has(events: &[SseEvent], name: &str) -> bool {
    events.iter().any(|e| e.event.as_deref() == Some(name))
}

fn count(events: &[SseEvent], name: &str) -> usize {
    events
        .iter()
        .filter(|e| e.event.as_deref() == Some(name))
        .count()
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_FunctionCall
#[test]
fn function_call_announces_streams_and_closes_with_joined_arguments() {
    let mut s = state();
    chunk(
        &mut s,
        json!({"choices": [{"delta": {"content": "let me check"}}]}),
    );
    let events = chunk(
        &mut s,
        tool_chunk(0, Some("call_1"), Some("get_weather"), r#"{"city":"#),
    );
    let item = &find(&events, "response.output_item.added")["item"];
    assert_eq!(item["id"], "fc_call_1");
    assert_eq!(item["type"], "function_call");
    assert!(item.get("arguments").is_some());
    assert!(
        has(&events, "response.output_text.done"),
        "text not closed before the call"
    );

    let events = chunk(&mut s, tool_chunk(0, None, None, r#""Jakarta"}"#));
    assert!(
        !has(&events, "response.output_item.added"),
        "tool item announced twice"
    );

    let events = chunk(&mut s, finish_chunk("tool_calls"));
    assert_eq!(
        find(&events, "response.function_call_arguments.done")["arguments"],
        r#"{"city":"Jakarta"}"#
    );
    let closed = &find(&events, "response.output_item.done")["item"];
    assert_eq!(closed["name"], "get_weather");
    assert_eq!(closed["call_id"], "call_1");
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_CustomToolCall
#[test]
fn custom_tool_call_unwraps_freeform_input() {
    let mut s = state();
    s.set_custom_tool_names(&["exec".to_owned()]);
    chunk(
        &mut s,
        tool_chunk(0, Some("call_2"), Some("exec"), r#"{"input":"ls -la"}"#),
    );
    let events = chunk(&mut s, finish_chunk("tool_calls"));
    assert!(!has(&events, "response.function_call_arguments.done"));
    assert_eq!(
        find(&events, "response.custom_tool_call_input.done")["input"],
        "ls -la"
    );
    let item = &find(&events, "response.output_item.done")["item"];
    assert_eq!(item["id"], "ctc_call_2");
    assert_eq!(item["type"], "custom_tool_call");
}

// go: internal/translator/responses_test.go::TestExtractCustomToolInput
#[test]
fn extract_custom_tool_input_cases() {
    for (input, want) in [
        (r#"{"input":"print(1)"}"#, "print(1)"),
        (r#"{"cmd":"ls"}"#, r#"{"cmd":"ls"}"#),
        ("{not json", "{not json"),
        ("ls -la", "ls -la"),
        ("{}", "{}"),
    ] {
        assert_eq!(custom_input(input), want, "{input}");
    }
}

// go: internal/translator/responses_test.go::TestFlushResponses_NoopAfterCompleted
#[test]
fn flush_is_a_noop_after_completion() {
    let mut s = state();
    chunk(&mut s, finish_chunk("stop"));
    assert!(has(&s.finish(), "response.completed"));
    assert!(s.finish().is_empty());
}

// go: internal/translator/responses_test.go::TestRecordCompletedOutputItem_OverwritesOnRepeatedClose
#[test]
fn repeated_close_overwrites_the_recorded_item() {
    let mut items = CompletedItems::default();
    items.insert(0, json!({"type": "message", "text": "first"}));
    items.insert(0, json!({"type": "message", "text": "second"}));
    let output = items.into_values();
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["text"], "second");
}

// go: internal/translator/responses_test.go::TestCollectCompletedOutputItems_EmptyIsArrayNotNull
#[test]
fn empty_output_marshals_as_array() {
    let payload = serde_json::to_string(&CompletedItems::default().into_values()).unwrap();
    assert_eq!(payload, "[]");
}

// go: internal/translator/responses_test.go::TestFormatResponsesSSE
#[test]
fn responses_sse_frame_shape() {
    let frame = format_responses_sse(&json!({"type": "response.created", "id": "resp_1"}));
    assert!(
        frame.starts_with("event: response.created\ndata: "),
        "{frame:?}"
    );
    assert!(frame.ends_with("\n\n"));
    assert!(frame.contains(r#""type":"response.created""#));
}

// go: internal/translator/responses_test.go::TestFormatResponsesFailedSSE
#[test]
fn responses_failed_sse_frame_shape() {
    let frame = format_responses_failed_sse(&json!({
        "code": "context_length_exceeded", "message": "Too long", "type": "invalid_request_error"
    }));
    assert!(
        frame.starts_with("event: response.failed\ndata: "),
        "{frame:?}"
    );
    assert!(frame.ends_with("\n\n"));
    assert!(frame.contains(r#""code":"context_length_exceeded""#));
    assert!(frame.contains(r#""status":"failed""#));
}

// go: internal/translator/responses_incomplete_test.go::TestTranslateOpenAIToResponses_TruncatedToolArgumentsAreIncomplete
#[test]
fn truncated_tool_arguments_are_incomplete() {
    struct Case {
        args: &'static str,
        custom: bool,
        finish: &'static str,
        event: &'static str,
        status: &'static str,
        reason: &'static str,
    }
    let cases = [
        Case {
            args: "{\"cmd\":\"python3 - <<'PY'\\n# line 1",
            custom: false,
            finish: "",
            event: "response.incomplete",
            status: "incomplete",
            reason: "tool_call_arguments_incomplete",
        },
        Case {
            args: "{",
            custom: false,
            finish: "",
            event: "response.incomplete",
            status: "incomplete",
            reason: "tool_call_arguments_incomplete",
        },
        Case {
            args: "{\"cmd\":\"python3 - <<'PY'\\n# line 1",
            custom: false,
            finish: "length",
            event: "response.incomplete",
            status: "incomplete",
            reason: "max_output_tokens",
        },
        Case {
            args: r#"{"cmd":"ls"}"#,
            custom: false,
            finish: "",
            event: "response.completed",
            status: "completed",
            reason: "",
        },
        Case {
            args: "",
            custom: false,
            finish: "",
            event: "response.completed",
            status: "completed",
            reason: "",
        },
        Case {
            args: "{\"input\":\"python3 - <<'PY'\\nprint(1)",
            custom: true,
            finish: "",
            event: "response.completed",
            status: "completed",
            reason: "",
        },
    ];
    for case in cases {
        let mut s = state();
        let name = if case.custom {
            s.set_custom_tool_names(&["exec".to_owned()]);
            "exec"
        } else {
            "exec_command"
        };
        chunk(&mut s, tool_chunk(0, Some("call_1"), Some(name), case.args));
        if !case.finish.is_empty() {
            chunk(&mut s, finish_chunk(case.finish));
        }
        let events = s.finish();
        let terminal = find(&events, case.event);
        assert_eq!(terminal["response"]["status"], case.status, "{}", case.args);
        assert_eq!(terminal["type"], case.event);
        let details = terminal["response"].get("incomplete_details");
        if case.reason.is_empty() {
            assert!(details.is_none(), "details on a complete turn: {details:?}");
        } else {
            assert_eq!(details.unwrap()["reason"], case.reason, "{}", case.args);
        }
    }
}

// go: internal/translator/responses_incomplete_test.go::TestTranslateOpenAIToResponses_TruncatedToolArgumentsStillCloseTheItem
#[test]
fn truncated_tool_arguments_still_close_the_item() {
    let truncated = "{\"cmd\":\"python3 - <<'PY'\\n# line 1";
    let mut s = state();
    chunk(
        &mut s,
        tool_chunk(0, Some("call_1"), Some("exec_command"), truncated),
    );
    let events = s.finish();
    assert_eq!(
        find(&events, "response.function_call_arguments.done")["arguments"],
        truncated
    );
    assert_eq!(
        find(&events, "response.output_item.done")["item"]["arguments"],
        truncated
    );
}

// go: internal/translator/responses_incomplete_test.go::TestTranslateOpenAIToResponses_IncompleteIsStickyAndTerminalIsSingle
#[test]
fn incomplete_is_sticky_and_terminal_is_single() {
    let mut s = state();
    chunk(
        &mut s,
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "call_1", "function": {"name": "a", "arguments": "{\"x\":"}},
            {"index": 1, "id": "call_2", "function": {"name": "b", "arguments": "{\"y\":1}"}}
        ]}}]}),
    );
    let events = s.finish();
    assert_eq!(count(&events, "response.incomplete"), 1);
    assert_eq!(count(&events, "response.completed"), 0);
    assert!(s.finish().is_empty());
}

// go: internal/translator/responses_incomplete_test.go::TestTranslateOpenAIToResponses_FinishReasonTerminalStatus
#[test]
fn finish_reason_decides_terminal_status() {
    for (finish, event, reason) in [
        ("length", "response.incomplete", "max_output_tokens"),
        ("content_filter", "response.incomplete", "content_filter"),
        ("stop", "response.completed", ""),
        ("", "response.completed", ""),
    ] {
        let mut s = state();
        chunk(
            &mut s,
            json!({"choices": [{"delta": {"content": "hello"}}]}),
        );
        if !finish.is_empty() {
            chunk(&mut s, finish_chunk(finish));
        }
        let events = s.finish();
        let response = &find(&events, event)["response"];
        let status = if reason.is_empty() {
            "completed"
        } else {
            "incomplete"
        };
        assert_eq!(response["status"], status, "{finish}");
        if reason.is_empty() {
            assert!(response.get("incomplete_details").is_none());
        } else {
            assert_eq!(response["incomplete_details"]["reason"], reason, "{finish}");
        }
    }
}

fn converted(body: &str) -> Value {
    let out = chat_response_to_responses(body.as_bytes()).expect("convert");
    serde_json::from_slice(&out).expect("json")
}

// go: internal/translator/responses_json_test.go::TestChatResponseToResponses
#[test]
fn chat_response_becomes_one_response_object() {
    let response = converted(
        r#"{"id":"chatcmpl-9","model":"gpt-x","choices":[{"index":0,"message":{"role":"assistant","content":"Hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":5}}"#,
    );
    assert_eq!(response["object"], "response");
    assert_eq!(response["status"], "completed");
    assert_eq!(response["output"].as_array().unwrap().len(), 1);
    assert_eq!(response["output"][0]["content"][0]["text"], "Hello");
    assert_eq!(response["usage"]["input_tokens"], 12);
    assert_eq!(response["usage"]["output_tokens"], 5);
}

// go: internal/translator/responses_json_test.go::TestChatResponseToResponses_RejectsUnusableBody
#[test]
fn chat_response_rejects_non_json() {
    assert!(chat_response_to_responses(b"not json").is_err());
}

// go: internal/translator/responses_json_test.go::TestChatResponseToResponses_TruncatedToolArgumentsStayConvertible
#[test]
fn chat_response_with_truncated_arguments_is_incomplete() {
    let response = converted(
        r#"{"id":"chatcmpl-9","model":"gpt-x","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"exec_command","arguments":"{\"cmd\":\"python3 - <<'PY'"}}]},"finish_reason":"tool_calls"}]}"#,
    );
    assert_eq!(response["status"], "incomplete");
    assert_eq!(
        response["incomplete_details"]["reason"],
        "tool_call_arguments_incomplete"
    );
}

// go: internal/translator/responses_json_test.go::TestChatResponseToResponses_ToolCallBecomesFunctionCallItem
#[test]
fn chat_response_tool_call_becomes_function_call_item() {
    let out = converted(
        r#"{"id":"chatcmpl-10","model":"gpt-x","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"jakarta\"}"}}]}}]}"#,
    )
    .to_string();
    for want in ["function_call", "get_weather", "call_1"] {
        assert!(out.contains(want), "{want} missing from {out}");
    }
}

const ALLOWED_TOOLS_BODY: &str = r#"[
    {"type":"function","name":"get_weather","parameters":{"type":"object"}},
    {"type":"function","name":"delete_db","parameters":{"type":"object"}},
    {"type":"custom","name":"exec","description":"Run shell"},
    {"type":"namespace","name":"mcp__node_repl","tools":[{"type":"function","name":"js","parameters":{"type":"object"}}]},
    {"type":"web_search"}
]"#;

fn allowed_request(tool_choice: &str) -> String {
    format!(r#"{{"input":"hi","tools":{ALLOWED_TOOLS_BODY},"tool_choice":{tool_choice}}}"#)
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

// go: internal/translator/responses_allowed_tools_test.go::TestResponsesToChatRequest_AllowedToolsFiltersAndMaps
#[test]
fn allowed_tools_filter_declarations_and_map_the_mode() {
    let cases = [
        (
            r#"{"type":"allowed_tools","mode":"required","tools":[{"type":"function","name":"get_weather"}]}"#,
            "required",
            "get_weather",
        ),
        (
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"get_weather"}]}"#,
            "auto",
            "get_weather",
        ),
        (
            r#"{"type":"allowed_tools","tools":[{"type":"function","name":"get_weather"}]}"#,
            "auto",
            "get_weather",
        ),
        (
            r#"{"type":"allowed_tools","mode":"any","tools":[{"type":"function","name":"get_weather"}]}"#,
            "required",
            "get_weather",
        ),
        (
            r#"{"type":"allowed_tools","mode":"none","tools":[{"type":"function","name":"get_weather"}]}"#,
            "none",
            "get_weather",
        ),
        (
            r#"{"type":"allowed_tools","allowed_tools":{"mode":"required","tools":[{"type":"function","function":{"name":"get_weather"}}]}}"#,
            "required",
            "get_weather",
        ),
        (
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"custom","name":"exec"}]}"#,
            "auto",
            "exec",
        ),
    ];
    for (choice, want_choice, want_tool) in cases {
        let out = responses_to_chat_request(allowed_request(choice).as_bytes()).expect(choice);
        let body: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(body["tool_choice"], want_choice, "{choice}");
        assert_eq!(tool_names(&body), [want_tool], "{choice}");
    }
    // A hosted web_search has no function, so an entry naming only it fails closed.
    let err = responses_to_chat_request(
        allowed_request(r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"web_search_preview_2025_03_11"}]}"#).as_bytes(),
    );
    assert!(err.is_err());
}

// go: internal/translator/responses_allowed_tools_test.go::TestResponsesToChatRequest_AllowedToolsFailsClosed
#[test]
fn allowed_tools_fail_closed() {
    let choices = [
        r#"{"type":"allowed_tools","mode":"required","tools":[]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"missing_tool"}]}"#,
        r#"{"type":"allowed_tools","mode":"required","tools":[{"type":"web_search"}]}"#,
        r#"{"type":"allowed_tools","mode":"bogus","tools":[{"type":"function","name":"get_weather"}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"web_search_preview_typo"}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"namespace","name":"mcp__node_repl"}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"namespace","namespace":"mcp__node_repl"}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace":"mcp__node_repl"}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace_name":"mcp__node_repl"}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace":""}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace":"   "}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace":123}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","function":{"name":"js","namespace":"mcp__node_repl"}}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","function":{"name":"js","namespace":""}}]}"#,
        r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"custom","custom":{"name":"exec","namespace_name":"mcp__node_repl"}}]}"#,
    ];
    for choice in choices {
        let err = responses_to_chat_request(allowed_request(choice).as_bytes()).expect_err(choice);
        assert!(
            err.to_string().contains("invalid tool choice"),
            "{choice}: {err}"
        );
    }
}

// go: internal/translator/responses_allowed_tools_test.go::TestResponsesToChatRequest_AllowedToolsAbsentUnchanged
#[test]
fn absent_tool_choice_keeps_every_declared_function() {
    let request = format!(r#"{{"input":"hi","tools":{ALLOWED_TOOLS_BODY}}}"#);
    let out = responses_to_chat_request(request.as_bytes()).unwrap();
    let body: Value = serde_json::from_slice(&out.body).unwrap();
    assert!(body.get("tool_choice").is_none_or(Value::is_null));
    assert_eq!(tool_names(&body).len(), 4);
}

// go: internal/proxy/executor/responses_bridge_test.go::TestParseChatChunk_LenientAboutProviderChunks
#[test]
fn provider_chunks_with_odd_json_still_deliver_their_answer() {
    let invalid_utf8 = String::from_utf8_lossy(
        b"{\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"caf\xc3\xa9 \xff\"}}]}",
    )
    .into_owned();
    let cases = [
        (
            "repeated member name",
            r#"{"id":"c1","id":"c2","choices":[{"index":0,"delta":{"content":"hi"}}]}"#.to_owned(),
            "hi",
        ),
        ("invalid utf-8 in the delta", invalid_utf8, "caf\u{e9} \u{fffd}"),
        (
            "unpaired surrogate escape",
            r#"{"id":"c1","choices":[{"index":0,"delta":{"content":"ok \ud83d"}}]}"#.to_owned(),
            "ok \u{fffd}",
        ),
        (
            "member key spelled with different casing",
            r#"{"Id":"c1","Choices":[{"Index":0,"Delta":{"Content":"hi"}}]}"#.to_owned(),
            "hi",
        ),
    ];
    for (name, payload, want) in cases {
        let mut s = state();
        let mut events = s.feed(SseEvent::data(payload));
        events.extend(s.finish());
        let answer: String = events
            .iter()
            .filter(|event| event.event.as_deref() == Some("response.output_text.delta"))
            .map(|event| {
                serde_json::from_str::<Value>(&event.data).expect("event json")["delta"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        assert_eq!(answer, want, "{name}: the provider sent an answer");
    }
}

// go: internal/translator/responses_allowed_tools_test.go::TestResponsesToChatRequest_AllowedToolsEmptyDeclarationFailsClosed
#[test]
fn allowed_tools_without_a_tools_key_fail_closed() {
    let err = responses_to_chat_request(
        allowed_request(r#"{"type":"allowed_tools","mode":"auto"}"#).as_bytes(),
    )
    .expect_err("fail closed");
    assert!(err.to_string().contains("invalid tool choice"));
}
