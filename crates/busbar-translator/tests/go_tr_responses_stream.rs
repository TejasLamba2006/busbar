use busbar_core::sse::SseEvent;
use busbar_translator::{StreamTranslator, responses::ResponsesTranslator};
use serde_json::Value;

fn feed(stream: &mut ResponsesTranslator, chunk: &str) -> Vec<SseEvent> {
    stream.feed(SseEvent::data(chunk))
}
fn names(events: &[SseEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| {
            serde_json::from_str::<Value>(&event.data)
                .ok()?
                .get("type")?
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}
fn event(events: &[SseEvent], name: &str) -> Value {
    events
        .iter()
        .filter_map(|e| serde_json::from_str::<Value>(&e.data).ok())
        .find(|v| v["type"] == name)
        .unwrap()
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_TextStream
#[test]
fn responses_text_stream_lifecycle() {
    let mut stream = ResponsesTranslator::new("m", true);
    let events = feed(
        &mut stream,
        r#"{"id":"chatcmpl-1","choices":[{"index":0,"delta":{"role":"assistant","content":"Hello"}}]}"#,
    );
    assert_eq!(
        names(&events),
        [
            "response.created",
            "response.in_progress",
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta"
        ]
    );
    assert_eq!(
        event(&events, "response.created")["response"]["id"],
        "resp_chatcmpl-1"
    );
    assert_eq!(
        event(&events, "response.output_text.delta")["delta"],
        "Hello"
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_SequenceNumbersAreMonotonic
#[test]
fn responses_sequence_numbers_monotonic() {
    let mut stream = ResponsesTranslator::new("m", true);
    let mut events = feed(&mut stream, r#"{"choices":[{"delta":{"content":"a"}}]}"#);
    events.extend(feed(
        &mut stream,
        r#"{"choices":[{"delta":{"content":"b"}}]}"#,
    ));
    events.extend(feed(
        &mut stream,
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
    ));
    for (index, value) in events
        .iter()
        .filter_map(|e| serde_json::from_str::<Value>(&e.data).ok())
        .enumerate()
    {
        assert_eq!(value["sequence_number"], index + 1);
    }
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_MessageItemOpenedOnce
#[test]
fn responses_message_item_opens_once() {
    let mut stream = ResponsesTranslator::new("m", true);
    for (idx, text) in ["a", "b", "c"].into_iter().enumerate() {
        let events = feed(
            &mut stream,
            &format!(r#"{{"choices":[{{"delta":{{"content":"{text}"}}}}]}}"#),
        );
        assert_eq!(
            names(&events).contains(&"response.output_item.added".into()),
            idx == 0
        );
        assert!(names(&events).contains(&"response.output_text.delta".into()));
    }
    assert_eq!(
        event(
            &feed(
                &mut stream,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#
            ),
            "response.output_text.done"
        )["text"],
        "abc"
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_ReasoningContent
#[test]
fn responses_reasoning_content_closes_before_answer() {
    let mut stream = ResponsesTranslator::new("m", true);
    let events = feed(
        &mut stream,
        r#"{"choices":[{"delta":{"reasoning_content":"thinking"}}]}"#,
    );
    assert!(names(&events).contains(&"response.reasoning_summary_part.added".into()));
    assert_eq!(
        event(&events, "response.reasoning_summary_text.delta")["delta"],
        "thinking"
    );
    assert!(
        names(&feed(
            &mut stream,
            r#"{"choices":[{"delta":{"content":"answer"}}]}"#
        ))
        .contains(&"response.reasoning_summary_text.done".into())
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_ReasoningDetails
#[test]
fn responses_reasoning_details_join() {
    let mut stream = ResponsesTranslator::new("m", true);
    let events = feed(
        &mut stream,
        r#"{"choices":[{"delta":{"reasoning_details":[{"text":"step one "},{"content":"step two"}]}}]}"#,
    );
    assert_eq!(
        event(&events, "response.reasoning_summary_text.delta")["delta"],
        "step one step two"
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_ThinkBlockSplit
#[test]
fn responses_think_block_split() {
    let mut stream = ResponsesTranslator::new("m", true);
    let events = feed(
        &mut stream,
        "{\"choices\":[{\"delta\":{\"content\":\"<\u{200b}think>reasoning<\u{200b}/think>answer\"}}]}",
    );
    assert_eq!(
        event(&events, "response.reasoning_summary_text.delta")["delta"],
        "reasoning"
    );
    assert_eq!(
        event(&events, "response.output_text.delta")["delta"],
        "answer"
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_ThinkBlockAcrossChunks
#[test]
fn responses_think_block_across_chunks() {
    let mut stream = ResponsesTranslator::new("m", true);
    assert!(
        !names(&feed(
            &mut stream,
            "{\"choices\":[{\"delta\":{\"content\":\"<\u{200b}think>more \"}}]}"
        ))
        .contains(&"response.output_text.delta".into())
    );
    assert_eq!(
        event(
            &feed(
                &mut stream,
                "{\"choices\":[{\"delta\":{\"content\":\"thought<\u{200b}/think>final\"}}]}"
            ),
            "response.output_text.delta"
        )["delta"],
        "final"
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_CloseReasoningIsIdempotent
#[test]
fn responses_reasoning_close_idempotent() {
    let mut stream = ResponsesTranslator::new("m", true);
    feed(
        &mut stream,
        r#"{"choices":[{"delta":{"reasoning_content":"t"}}]}"#,
    );
    assert!(
        names(&feed(
            &mut stream,
            r#"{"choices":[{"delta":{"content":"a"}}]}"#
        ))
        .contains(&"response.reasoning_summary_text.done".into())
    );
    assert!(
        !names(&feed(
            &mut stream,
            r#"{"choices":[{"delta":{"content":"b"}}]}"#
        ))
        .contains(&"response.reasoning_summary_text.done".into())
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_ToolCallWaitsForNameAndID
#[test]
fn responses_tool_call_waits_for_name_and_id() {
    let mut stream = ResponsesTranslator::new("m", true);
    assert!(
        !names(&feed(
            &mut stream,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"exec"}}]}}]}"#
        ))
        .contains(&"response.output_item.added".into())
    );
    assert!(
        names(&feed(
            &mut stream,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_9"}]}}]}"#
        ))
        .contains(&"response.output_item.added".into())
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_UsageFromEmptyChoicesChunk
#[test]
fn responses_usage_from_empty_choices_chunk() {
    let mut stream = ResponsesTranslator::new("m", true);
    feed(
        &mut stream,
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
    );
    assert!(feed(&mut stream, r#"{"usage":{"prompt_tokens":10,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":3},"completion_tokens_details":{"reasoning_tokens":2}}}"#).is_empty());
    let payload = event(&stream.finish(), "response.completed")["response"].clone();
    assert_eq!(payload["usage"]["input_tokens"], 10);
    assert_eq!(payload["usage"]["input_tokens_details"]["cached_tokens"], 3);
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_NoUsageOmitsUsageField
#[test]
fn responses_no_usage_omits_usage() {
    let mut stream = ResponsesTranslator::new("m", true);
    feed(&mut stream, r#"{"choices":[{"delta":{"content":"hi"}}]}"#);
    assert!(
        event(&stream.finish(), "response.completed")["response"]
            .get("usage")
            .is_none()
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_DefersCompletionToFlush
#[test]
fn responses_defers_completion_to_flush() {
    let mut stream = ResponsesTranslator::new("m", true);
    assert!(
        !names(&feed(
            &mut stream,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#
        ))
        .contains(&"response.completed".into())
    );
    assert!(names(&stream.finish()).contains(&"response.completed".into()));
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_CompletesImmediatelyOnPivotHop
#[test]
fn responses_completes_on_pivot_finish() {
    let mut stream = ResponsesTranslator::new("m", false);
    assert!(
        names(&feed(
            &mut stream,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#
        ))
        .contains(&"response.completed".into())
    );
}

// go: internal/translator/responses_test.go::TestTranslateOpenAIToResponses_EmptyChunkIsNoop
#[test]
fn responses_empty_chunk_noop() {
    assert!(feed(&mut ResponsesTranslator::new("m", true), "{}").is_empty());
}

// go: internal/translator/responses_test.go::TestResponsesCompletedCarriesOutput
#[test]
fn responses_completed_carries_output() {
    let mut stream = ResponsesTranslator::new("m", true);
    feed(
        &mut stream,
        r#"{"choices":[{"delta":{"content":"the answer"}}]}"#,
    );
    feed(
        &mut stream,
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
    );
    let response = &event(&stream.finish(), "response.completed")["response"];
    assert_eq!(response["output"][0]["type"], "message");
    assert_eq!(response["output"][0]["content"][0]["text"], "the answer");
}

// go: internal/translator/responses_test.go::TestResponsesCompletedOutputIsOrderedByIndex
#[test]
fn responses_completed_output_ordered_by_index() {
    let mut stream = ResponsesTranslator::new("m", true);
    feed(
        &mut stream,
        r#"{"choices":[{"index":0,"delta":{"reasoning_content":"think"}}]}"#,
    );
    feed(
        &mut stream,
        r#"{"choices":[{"index":1,"delta":{"content":"answer"}}]}"#,
    );
    feed(
        &mut stream,
        r#"{"choices":[{"index":2,"delta":{"tool_calls":[{"index":2,"id":"call_x","function":{"name":"lookup","arguments":"{}"}}]}}]}"#,
    );
    let output = event(&stream.finish(), "response.completed")["response"]["output"].clone();
    assert_eq!(
        output
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["reasoning", "message", "function_call"]
    );
}
