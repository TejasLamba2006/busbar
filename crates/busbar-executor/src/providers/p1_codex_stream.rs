use super::CodexStream;
use busbar_core::sse::SseEvent;
use busbar_translator::StreamTranslator;
use serde_json::Value;

fn first_chunk(events: Vec<SseEvent>) -> Value {
    serde_json::from_str(&events[0].data).expect("Codex stream chunk JSON")
}

// go: internal/proxy/executor/stream_test.go::TestProcessCodexEvent_StableToolCallID
#[test]
fn tool_argument_deltas_keep_upstream_call_id_and_index() {
    let mut stream = CodexStream::default();
    for delta in [
        r#"{"type":"response.function_call_arguments.delta","call_id":"call_abc","delta":"{\"path\":\"","name":"Read"}"#,
        r#"{"type":"response.function_call_arguments.delta","call_id":"call_abc","delta":"/tmp\"}","name":"Read"}"#,
    ] {
        let chunk = first_chunk(stream.feed(SseEvent::data(delta)));
        assert_eq!(
            chunk["choices"][0]["delta"]["tool_calls"][0]["id"],
            "call_abc"
        );
        assert_eq!(chunk["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
    }
}

// go: internal/proxy/executor/stream_test.go::TestProcessCodexEvent_DoneDoesNotAppendConflictingSnapshot
#[test]
fn conflicting_snapshot_does_not_append_to_streamed_arguments() {
    let mut stream = CodexStream::default();
    stream.feed(SseEvent::data(r#"{"type":"response.function_call_arguments.delta","call_id":"call_abc","delta":"{}","name":"Read"}"#));
    assert!(stream.feed(SseEvent::data(r#"{"type":"response.function_call_arguments.done","call_id":"call_abc","name":"Read","arguments":"{\"path\":\"/tmp\"}"}"#)).is_empty());
}

// go: internal/proxy/executor/stream_test.go::TestProcessCodexEvent_DoneSuffixKeepsDeltaOnlyToolCallID
#[test]
fn snapshot_suffix_retains_call_id_when_added_without_name() {
    let mut stream = CodexStream::default();
    stream.feed(SseEvent::data(r#"{"type":"response.function_call_arguments.delta","call_id":"call_abc","delta":"{\"path\":"}"#));
    let chunk = first_chunk(stream.feed(SseEvent::data(r#"{"type":"response.function_call_arguments.done","call_id":"call_abc","arguments":"{\"path\":\"/tmp\"}"}"#)));
    assert_eq!(
        chunk["choices"][0]["delta"]["tool_calls"][0]["id"],
        "call_abc"
    );
    assert_eq!(chunk["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
}

// go: internal/proxy/executor/stream_test.go::TestProcessCodexEvent_OutputItemDone_NoDuplicateArguments
#[test]
fn output_item_done_emits_only_arguments_not_already_streamed() {
    let mut stream = CodexStream::default();
    assert!(!stream.feed(SseEvent::data(r#"{"type":"response.function_call_arguments.delta","call_id":"call_1","delta":"{\"q\":\"*.yaml\"}","name":"search_file"}"#)).is_empty());
    assert!(stream.feed(SseEvent::data(r#"{"type":"response.output_item.done","item":{"type":"function_call","call_id":"call_1","arguments":"{\"q\":\"*.yaml\"}"}}"#)).is_empty());
    let mut no_delta = CodexStream::default();
    assert!(!no_delta.feed(SseEvent::data(r#"{"type":"response.output_item.done","item":{"type":"function_call","call_id":"call_2","arguments":"{\"q\":\"*.yaml\"}"}}"#)).is_empty());
}

// go: internal/proxy/executor/stream_test.go::TestProcessCodexEvent_OutputItemAdded_FunctionCall
#[test]
fn output_item_added_announces_tool_and_completed_tool_terminal() {
    let mut stream = CodexStream::default();
    let added = first_chunk(stream.feed(SseEvent::data(r#"{"type":"response.output_item.added","item":{"id":"item_123","type":"function_call","call_id":"call_abc123","name":"view_file"}}"#)));
    let tool = &added["choices"][0]["delta"]["tool_calls"][0];
    assert_eq!(tool["id"], "call_abc123");
    assert_eq!(tool["type"], "function");
    assert_eq!(tool["function"]["name"], "view_file");
    stream.feed(SseEvent::data(r#"{"type":"response.function_call_arguments.delta","item_id":"item_123","call_id":"call_abc123","delta":"{\"path\":\"file.go\"}"}"#));
    let terminal = first_chunk(stream.feed(SseEvent::data(r#"{"type":"response.completed","response":{"id":"resp_test","usage":{"input_tokens":10,"output_tokens":5}}}"#)));
    assert_eq!(terminal["choices"][0]["finish_reason"], "tool_calls");
}

// go: internal/proxy/executor/opencode_go_v069_test.go::TestProcessCodexEvent_ParallelToolCallsItemKeying
#[test]
fn parallel_tool_calls_are_keyed_by_item() {
    let mut stream = CodexStream::default();
    let mut feed = |data: &str| {
        let events = stream.feed(SseEvent::data(data));
        assert_eq!(events.len(), 1, "expected 1 chunk for {data}");
        first_chunk(events)
    };
    // Item 0 added, then item 1 (in parallel, before item 0's delta).
    feed(r#"{"type":"response.output_item.added","item_id":"item_0","item":{"id":"item_0","call_id":"call_zero","type":"function_call","name":"tool_a"}}"#);
    feed(r#"{"type":"response.output_item.added","item_id":"item_1","item":{"id":"item_1","call_id":"call_one","type":"function_call","name":"tool_b"}}"#);
    let delta0 = feed(r#"{"type":"response.function_call_arguments.delta","item_id":"item_0","delta":"{\"arg\": 0}"}"#);
    let delta1 = feed(r#"{"type":"response.function_call_arguments.delta","item_id":"item_1","delta":"{\"arg\": 1}"}"#);
    assert_eq!(delta0["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
    assert_eq!(
        delta1["choices"][0]["delta"]["tool_calls"][0]["index"],
        1,
        "parallel tool call collision: {delta1}"
    );
}

// go: internal/proxy/executor/stream_test.go::TestProcessCodexEvent_ReasoningSummaryDelta
#[test]
fn reasoning_summary_delta_maps_to_reasoning_content() {
    let mut stream = CodexStream::default();
    let chunk = first_chunk(stream.feed(SseEvent::data(r#"{"type":"response.reasoning_summary_text.delta","delta":"Thinking through the logic..."}"#)));
    assert_eq!(
        chunk["choices"][0]["delta"]["reasoning_content"],
        "Thinking through the logic..."
    );
}
