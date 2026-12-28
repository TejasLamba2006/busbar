//! Go `responses_markdown_test.go` ports: streamed text never splits a Markdown opener.

use super::{
    ResponsesTranslator,
    markdown::{MAX_MARKDOWN_HOLD, hold_boundary},
};
use crate::StreamTranslator;
use busbar_core::sse::SseEvent;
use serde_json::{Value, json};

fn state() -> ResponsesTranslator {
    ResponsesTranslator::new("test-model", true)
}

fn content(stream: &mut ResponsesTranslator, text: &str) -> Vec<SseEvent> {
    stream.feed(SseEvent::data(
        json!({"choices": [{"index": 0, "delta": {"content": text}}]}).to_string(),
    ))
}

fn tool_call(stream: &mut ResponsesTranslator) -> Vec<SseEvent> {
    stream.feed(SseEvent::data(
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [
            {"index": 0, "id": "call_1", "function": {"name": "get_weather", "arguments": "{}"}}
        ]}}]})
        .to_string(),
    ))
}

fn names(events: &[SseEvent]) -> Vec<String> {
    events.iter().filter_map(|e| e.event.clone()).collect()
}

fn data(events: &[SseEvent], name: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|e| e.event.as_deref() == Some(name))
        .map(|e| serde_json::from_str(&e.data).expect("event json"))
        .collect()
}

fn deltas(events: &[SseEvent]) -> Vec<String> {
    data(events, "response.output_text.delta")
        .iter()
        .map(|d| d["delta"].as_str().unwrap().to_owned())
        .collect()
}

/// Replays content chunks and returns every text delta plus the final `output_text.done` text.
fn collect(chunks: &[&str]) -> (Vec<String>, String) {
    let mut stream = state();
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(content(&mut stream, chunk));
    }
    events.extend(stream.finish());
    let done = data(&events, "response.output_text.done")
        .first()
        .map(|d| d["text"].as_str().unwrap().to_owned())
        .unwrap_or_default();
    (deltas(&events), done)
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_SplitMarkersAreNeverPartialDeltas
#[test]
fn split_markers_are_never_partial_deltas() {
    let cases: [(&[&str], &str, &str); 3] = [
        (&["see `", "code` here"], "see `code` here", "see `"),
        (&["a **", "bold** b"], "a **bold** b", "a **"),
        (
            &["before\n```g", "o\nx := 1\n```\nafter"],
            "before\n```go\nx := 1\n```\nafter",
            "before\n```g",
        ),
    ];
    for (chunks, want, bad) in cases {
        let (deltas, done) = collect(chunks);
        assert_eq!(deltas.concat(), want);
        assert_eq!(done, want);
        assert!(
            !deltas.iter().any(|d| d == bad),
            "partial opener emitted: {deltas:?}"
        );
    }
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_ClosingFenceAndTrailingFlush
#[test]
fn closing_fence_is_emitted_and_trailing_marker_flushed() {
    let (deltas, done) = collect(&["```", "plain text"]);
    assert_eq!(deltas[0], "```");
    assert_eq!(deltas.concat(), "```plain text");
    assert_eq!(done, "```plain text");

    let (deltas, done) = collect(&["done **"]);
    assert_eq!(deltas.concat(), "done **");
    assert_eq!(done, "done **");
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_FenceInfoHeldIntact
#[test]
fn fence_info_is_held_intact() {
    let (deltas, done) = collect(&["before\n```g", "o\nx := 1\n```\nafter"]);
    assert!(!deltas.iter().any(|d| d == "`" || d == "``"), "{deltas:?}");
    let want = "before\n```go\nx := 1\n```\nafter";
    assert_eq!(deltas.concat(), want);
    assert_eq!(done, want);
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_PlainTextUnchanged
#[test]
fn plain_text_is_unchanged() {
    let (deltas, done) = collect(&["hello ", "world"]);
    assert_eq!(deltas.concat(), "hello world");
    assert_eq!(done, "hello world");
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_FenceInfoCapEmitsWhole
#[test]
fn over_cap_fence_info_is_emitted_whole() {
    let long = format!("```{}", "x".repeat(MAX_MARKDOWN_HOLD * 4));
    assert_eq!(hold_boundary(&long), (long, String::new()));
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_LongRunEmittedWhole
#[test]
fn long_runs_are_complete_not_openers() {
    for run in ["`", "*"] {
        let input = run.repeat(MAX_MARKDOWN_HOLD + 1);
        assert_eq!(hold_boundary(&input), (input, String::new()));
    }
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_HoldOnlyStreamFlushedWhole
#[test]
fn hold_only_stream_is_flushed_whole() {
    for chunks in [&["```g"][..], &["**"], &["`", "`"]] {
        let want = chunks.concat();
        let (deltas, done) = collect(chunks);
        assert_eq!(deltas.concat(), want, "{chunks:?}");
        assert_eq!(done, want, "{chunks:?}");
    }
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_EarlierCompleteFenceStillHoldsTrailingOpener
#[test]
fn earlier_complete_fence_still_holds_trailing_opener() {
    let cases: [(&[&str], &str, &str); 2] = [
        (
            &["```py\nx = 1\n```p", "y\n```\ndone"],
            "```py\nx = 1\n```py\n```\ndone",
            "```py\nx = 1\n```p",
        ),
        (
            &["```go", "\nx := 1\n```p", "y\n```\ndone"],
            "```go\nx := 1\n```py\n```\ndone",
            "```go\nx := 1\n```p",
        ),
    ];
    for (chunks, want, bad) in cases {
        let (deltas, done) = collect(chunks);
        assert_eq!(deltas.concat(), want);
        assert_eq!(done, want);
        assert!(!deltas.iter().any(|d| d == bad), "{deltas:?}");
    }
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_LifecycleOrderWithFlush
#[test]
fn lifecycle_order_with_flush() {
    let mut stream = state();
    let mut events = content(&mut stream, "answer **");
    events.extend(stream.finish());
    assert_eq!(
        names(&events),
        [
            "response.created",
            "response.in_progress",
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta",
            "response.output_text.delta",
            "response.output_text.done",
            "response.content_part.done",
            "response.output_item.done",
            "response.completed",
        ]
    );
    assert_eq!(deltas(&events).concat(), "answer **");
    assert_eq!(
        data(&events, "response.output_text.done")[0]["text"],
        "answer **"
    );
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_CompletedFenceThenTextEmitted
#[test]
fn completed_fence_then_text_is_emitted() {
    let text = "```py\nx = 1\n```\nplain tail";
    assert_eq!(hold_boundary(text), (text.to_owned(), String::new()));
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_CompletedFenceThenBoldOpenerHeld
#[test]
fn completed_fence_then_bold_opener_is_held() {
    let (emit, hold) = hold_boundary("```py\nx = 1\n```\nbold **");
    assert_eq!(hold, "**");
    assert_eq!(emit, "```py\nx = 1\n```\nbold ");
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_ToolOnlyEmitsNoMessageEvents
#[test]
fn tool_only_turn_emits_no_message_events() {
    let mut stream = state();
    let events = tool_call(&mut stream);
    let got = names(&events);
    for banned in [
        "response.content_part.added",
        "response.output_text.delta",
        "response.output_text.done",
        "response.content_part.done",
    ] {
        assert!(
            !got.iter().any(|n| n == banned),
            "tool-only turn emitted {banned}"
        );
    }
    assert_eq!(
        data(&events, "response.output_item.added")[0]["item"]["type"],
        "function_call"
    );
    assert_eq!(
        got,
        [
            "response.created",
            "response.in_progress",
            "response.output_item.added",
            "response.function_call_arguments.delta",
        ]
    );
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_HoldFlushedBeforeToolCall
#[test]
fn hold_is_flushed_before_the_tool_call() {
    let mut stream = state();
    let mut events = content(&mut stream, "answer **");
    events.extend(tool_call(&mut stream));
    assert_eq!(
        names(&events),
        [
            "response.created",
            "response.in_progress",
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta",
            "response.output_text.delta",
            "response.output_text.done",
            "response.content_part.done",
            "response.output_item.done",
            "response.output_item.added",
            "response.function_call_arguments.delta",
        ]
    );
    assert_eq!(data(&events, "response.output_text.done").len(), 1);
}

// go: internal/translator/responses_markdown_test.go::TestHoldMarkdownBoundary_FlushesBeforeLengthTerminal
#[test]
fn hold_flushes_before_length_terminal() {
    let mut stream = state();
    let mut events = content(&mut stream, "answer **");
    assert_eq!(deltas(&events).concat(), "answer ");
    assert_eq!(stream.holds[&0], "**");
    events.extend(stream.feed(SseEvent::data(
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "length"}]}).to_string(),
    )));
    let early = names(&events);
    assert!(
        !early
            .iter()
            .any(|n| n == "response.incomplete" || n == "response.completed"),
        "terminal event before the flush: {early:?}"
    );
    events.extend(stream.finish());
    assert_eq!(deltas(&events).concat(), "answer **");
    assert_eq!(
        data(&events, "response.output_text.done")[0]["text"],
        "answer **"
    );
    let all = names(&events);
    let done = all
        .iter()
        .position(|n| n == "response.output_text.done")
        .unwrap();
    let terminal = all.iter().position(|n| n == "response.incomplete").unwrap();
    assert!(done < terminal, "{all:?}");
    assert_eq!(
        data(&events, "response.incomplete")[0]["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );
}
