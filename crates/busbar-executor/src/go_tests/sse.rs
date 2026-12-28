//! internal/proxy/sse_test.go, sse_patchers_test.go, sse_done_boundary_test.go,
//! sse_empty_finish_test.go, sse_error_test.go.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::support::{SharedBuf, copy, copy_with, error_frame, one_byte, whole};
use crate::{
    sse_copy::{Patcher, STOP_TERMINAL, TOOL_CALLS_TERMINAL, TRUNCATED_TERMINAL},
    sse_error::{SSE_DONE_FRAME, StreamErrorFormat},
    sse_heartbeat::{HeartbeatLane, HeartbeatWriter},
};

/// Stand-in for a provider patcher (CodeBuddy's live relay does this inline): the patcher
/// plumbing of `SseCopier` is what these tests exercise.
fn empty_finish_to_null(payload: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(payload) else {
        return payload.to_vec();
    };
    for choice in value["choices"].as_array_mut().into_iter().flatten() {
        for key in ["finish_reason", "stop_reason"] {
            if choice.get(key).and_then(|reason| reason.as_str()) == Some("") {
                choice[key] = serde_json::Value::Null;
            }
        }
    }
    serde_json::to_vec(&value).unwrap_or_else(|_| payload.to_vec())
}

async fn scan(chunks: &[&str]) -> Vec<String> {
    let mut parser = busbar_core::sse::SseParser::new();
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(parser.push(chunk.as_bytes()));
    }
    events.extend(parser.finish());
    events
        .into_iter()
        .map(|event| event.data)
        .filter(|data| !data.is_empty())
        .collect()
}

#[tokio::test]
async fn scan_stream_chunks() {
    // go: internal/proxy/sse_test.go::TestScanStreamChunks
    let chunks =
        scan(&["data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n"])
            .await;
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[1], "[DONE]");
}

#[tokio::test]
async fn scan_stream_accumulates_events() {
    // go: internal/proxy/sse_test.go::TestScanStreamAccumulatesEvents
    // Multi-line data payload, keep-alive, comment and CRLF endings.
    let chunks = scan(&[
        ": keep-alive\r\ndata: {\"a\":1,\r\ndata: \"b\":2}\r\n\r\ndata: \r\n\r\ndata: [DONE]\r\n",
    ])
    .await;
    assert_eq!(chunks, ["{\"a\":1,\n\"b\":2}", "[DONE]"]);
}

fn heartbeat(buf: &SharedBuf, interval_ms: u64, lane: HeartbeatLane) -> HeartbeatWriter<SharedBuf> {
    HeartbeatWriter::new(
        buf.clone(),
        Duration::from_millis(interval_ms),
        lane,
        CancellationToken::new(),
    )
}

async fn sleep(millis: u64) {
    tokio::time::sleep(Duration::from_millis(millis)).await;
}

#[tokio::test]
async fn heartbeat_writer_emits_keep_alive_when_idle() {
    // go: internal/proxy/sse_test.go::TestHeartbeatWriter_EmitsKeepAliveWhenIdle
    let buf = SharedBuf::default();
    let writer = heartbeat(&buf, 25, HeartbeatLane::Comment);
    sleep(70).await; // two idle ticks
    assert!(
        buf.string().contains(": keep-alive\n\n"),
        "{:?}",
        buf.string()
    );
    assert!(buf.was_flushed());
    writer.close();
}

#[tokio::test]
async fn heartbeat_writer_active_stream_delays_keep_alive() {
    // go: internal/proxy/sse_test.go::TestHeartbeatWriter_ActiveStreamDelaysKeepAlive
    let buf = SharedBuf::default();
    let writer = heartbeat(&buf, 50, HeartbeatLane::Comment);
    for _ in 0..4 {
        sleep(15).await;
        writer.write(b"data: chunk\n\n").unwrap();
    }
    let out = buf.string();
    assert!(
        !out.contains(": keep-alive\n\n"),
        "keep-alive while active: {out:?}"
    );
    assert!(out.contains("data: chunk\n\n"), "{out:?}");
    writer.close();
}

#[tokio::test]
async fn heartbeat_writer_closes_on_context_cancel() {
    // go: internal/proxy/sse_test.go::TestHeartbeatWriter_ClosesOnContextCancel
    let cancel = CancellationToken::new();
    let buf = SharedBuf::default();
    let writer = HeartbeatWriter::new(
        buf.clone(),
        Duration::from_millis(20),
        HeartbeatLane::Comment,
        cancel.clone(),
    );
    cancel.cancel();
    sleep(50).await;
    assert!(writer.write(b"after close").is_err());
}

#[tokio::test]
async fn heartbeat_writer_with_frame_emits_custom_frame_only() {
    // go: internal/proxy/sse_test.go::TestHeartbeatWriterWithFrame_EmitsCustomFrameOnly
    let buf = SharedBuf::default();
    let writer = heartbeat(&buf, 20, HeartbeatLane::Frame(b"\n\n".to_vec()));
    sleep(70).await;
    let out = buf.string();
    assert!(
        out.contains("\n\n"),
        "expected empty keep-alive frame, got {out:?}"
    );
    assert!(
        !out.contains(": keep-alive"),
        "custom frame emitted the comment: {out:?}"
    );
    assert!(buf.was_flushed());
    writer.close();
}

#[tokio::test]
async fn heartbeat_writer_with_frame_nil_frame_keeps_default() {
    // go: internal/proxy/sse_test.go::TestHeartbeatWriterWithFrame_NilFrameKeepsDefault
    // An absent frame and an empty one both fall back to the comment heartbeat.
    for lane in [HeartbeatLane::Comment, HeartbeatLane::Frame(Vec::new())] {
        let buf = SharedBuf::default();
        let writer = heartbeat(&buf, 20, lane);
        sleep(60).await;
        assert!(
            buf.string().contains(": keep-alive\n\n"),
            "{:?}",
            buf.string()
        );
        writer.close();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_writer_with_frame_frame_never_splits_data_write() {
    // go: internal/proxy/sse_test.go::TestHeartbeatWriterWithFrame_FrameNeverSplitsDataWrite
    let buf = SharedBuf::default();
    let writer = heartbeat(&buf, 1, HeartbeatLane::Frame(b"\n\n".to_vec()));
    let payload = "data: {\"candidates\":[]}\n\n";
    for _ in 0..200 {
        writer.write(payload.as_bytes()).unwrap();
    }
    assert_eq!(buf.string().matches(payload).count(), 200);
    writer.close();
}

#[test]
fn sse_copy_synthesizes_terminal_on_abrupt_close() {
    // go: internal/proxy/sse_test.go::TestSSECopy_SynthesizesTerminalOnAbruptClose
    // Content arrives but EOF comes before finish_reason or [DONE].
    let (out, result) = copy(whole(
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
    ));
    result.unwrap();
    assert!(
        out.contains("\"finish_reason\":\"network_error\""),
        "{out:?}"
    );
    assert!(out.contains("data: [DONE]\n\n"), "{out:?}");

    // A native finish_reason and [DONE] gain no duplicate terminal.
    let (out, result) = copy(whole(
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
    ));
    result.unwrap();
    assert!(!out.contains("network_error"), "{out:?}");
    assert_eq!(out.matches("[DONE]").count(), 1, "{out:?}");

    // An unterminated tail is separated from [DONE] cleanly.
    let (out, result) = copy(whole(
        "data: {\"choices\":[{\"delta\":{\"content\":\"tail\"}}]}",
    ));
    result.unwrap();
    assert!(
        !out.contains("}}data: [DONE]") && !out.contains("}}\ndata: [DONE]"),
        "{out:?}"
    );
    assert!(out.ends_with("data: [DONE]\n\n"), "{out:?}");

    // Claude stop_reason and message_stop are terminals: no network_error.
    let (out, result) = copy(whole(concat!(
        "event: message_start\ndata: {\"type\":\"message_start\"}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    )));
    result.unwrap();
    assert!(!out.contains("network_error"), "{out:?}");
    assert!(out.contains("data: [DONE]\n\n"), "{out:?}");
}

#[test]
fn sse_copy_injects_stop_before_bare_done() {
    // go: internal/proxy/sse_test.go::TestSSECopy_InjectsStopBeforeBareDone
    for stream in [
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]",
    ] {
        let (out, result) = copy(whole(stream));
        result.unwrap();
        assert!(
            out.contains("\"finish_reason\":\"stop\""),
            "expected injected stop: {out:?}"
        );
        assert!(
            !out.contains("network_error"),
            "deliberate DONE is not network_error: {out:?}"
        );
        let stop = out.find("\"finish_reason\":\"stop\"").unwrap();
        let done = out.find("data: [DONE]").expect("sentinel");
        assert!(stop < done, "terminal must precede [DONE]: {out:?}");
        assert_eq!(out.matches("[DONE]").count(), 1, "{out:?}");
    }

    // Sentinel split across reads still gains a terminal.
    let raw = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
    let (out, result) = copy(one_byte(raw));
    result.unwrap();
    assert!(out.contains("\"finish_reason\":\"stop\""), "{out:?}");
    assert_eq!(out.matches("[DONE]").count(), 1, "{out:?}");

    // [DONE] mentioned inside content does not end the stream.
    let raw = "data: {\"choices\":[{\"delta\":{\"content\":\"say [DONE] now\"}}]}\n\n";
    let (out, result) = copy(whole(raw));
    result.unwrap();
    assert!(out.contains("say [DONE] now"), "{out:?}");
    assert!(
        out.contains("\"finish_reason\":\"network_error\""),
        "{out:?}"
    );
    assert!(out.ends_with("data: [DONE]\n\n"), "{out:?}");

    // A read error closes the stream with an in-band error frame, not a finish_reason.
    let reads = vec![
        Ok(b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".to_vec()),
        Err("connection reset by peer".to_owned()),
    ];
    let (out, result) = copy(reads);
    assert!(result.is_err(), "the upstream read error must be reported");
    assert!(
        out.contains("{\"error\":{\"message\":\"upstream connection lost\""),
        "{out:?}"
    );
    assert!(
        !out.contains("finish_reason"),
        "abort fabricated a finish_reason: {out:?}"
    );
    assert!(out.ends_with("data: [DONE]\n\n"), "{out:?}");
}

#[test]
fn sse_copy_keeps_single_terminal_on_compliant_stream() {
    // go: internal/proxy/sse_test.go::TestSSECopy_KeepsSingleTerminalOnCompliantStream
    for stream in [
        concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ),
        concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"finish_reason\":\"tool_calls\",\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"f\",\"arguments\":\"{}\"}}]}}]}\n\n",
            "data: [DONE]\n\n",
        ),
        concat!(
            "event: message_start\ndata: {\"type\":\"message_start\"}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
            "data: [DONE]\n\n",
        ),
    ] {
        let (out, result) = copy(whole(stream));
        result.unwrap();
        assert_eq!(
            out.matches(STOP_TERMINAL).count(),
            0,
            "injected on a closed stream: {out:?}"
        );
        assert_eq!(
            out.matches(TRUNCATED_TERMINAL).count(),
            0,
            "reported truncated: {out:?}"
        );
        assert_eq!(out.matches("data: [DONE]").count(), 1, "{out:?}");
    }
}

#[test]
fn sse_copy_quoted_terminal_inside_content_is_not_a_terminal() {
    // go: internal/proxy/sse_test.go::TestSSECopy_QuotedTerminalInsideContentIsNotATerminal
    let stream = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"field: \\\"finish_reason\\\": \\\"stop\\\"\"},\"finish_reason\":null}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (out, result) = copy(whole(stream));
    result.unwrap();
    assert!(out.contains("field:"), "content did not survive: {out:?}");
    assert_eq!(out.matches(STOP_TERMINAL).count(), 1, "{out:?}");
}

#[test]
fn sse_copy_responses_completed_is_terminal() {
    // go: internal/proxy/sse_test.go::TestSSECopy_ResponsesCompletedIsTerminal
    let stream = concat!(
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\"}}\n\n",
    );
    let (out, result) = copy(whole(stream));
    result.unwrap();
    assert!(!out.contains("network_error"), "{out:?}");
    assert!(!out.contains(STOP_TERMINAL), "{out:?}");
    assert!(out.contains("response.completed"), "{out:?}");
}

#[test]
fn sse_copy_single_done_sentinel_unterminated() {
    // go: internal/proxy/sse_test.go::TestSSECopy_SingleDoneSentinel_Unterminated
    for stream in ["data: [DONE]", "data: [DONE]\n\n", "data: [DONE]\r\n\r\n"] {
        for chunked in [false, true] {
            let reads = if chunked {
                one_byte(stream)
            } else {
                whole(stream)
            };
            let (out, result) = copy(reads);
            result.unwrap();
            assert_eq!(
                out.matches("data: [DONE]").count(),
                1,
                "{stream:?}: {out:?}"
            );
            assert!(
                !out.contains("[DONE]data:") && !out.contains("[DONE]\ndata:"),
                "{out:?}"
            );
            assert!(out.ends_with("data: [DONE]\n\n"), "{out:?}");
        }
    }
}

#[test]
fn sse_copy_single_done_sentinel_after_content() {
    // go: internal/proxy/sse_test.go::TestSSECopy_SingleDoneSentinel_AfterContent
    let content = concat!(
        "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"m\",",
        "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
    );
    for tail in ["data: [DONE]", "data: [DONE]\n\n", "data: [DONE]\r\n\r\n"] {
        let (out, result) = copy(whole(&format!("{content}{tail}")));
        result.unwrap();
        assert!(out.contains("\"content\":\"hi\""), "{out:?}");
        assert_eq!(out.matches("data: [DONE]").count(), 1, "{tail:?}: {out:?}");
        assert!(out.ends_with("data: [DONE]\n\n"), "{out:?}");
    }
}

#[test]
fn sse_copy_lifts_reasoning_aliases() {
    // go: internal/proxy/sse_patchers_test.go::TestSSECopy_LiftsReasoningAliases
    let upstream = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"step 1\"}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"answer\"}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let lift: Patcher = Box::new(|payload| {
        let text = String::from_utf8_lossy(payload);
        if text.contains("\"reasoning\":") {
            return text
                .replacen(
                    "\"reasoning\":\"step 1\"",
                    "\"reasoning\":\"step 1\",\"reasoning_content\":\"step 1\"",
                    1,
                )
                .into_bytes();
        }
        payload.to_vec()
    });
    let (out, result) = copy_with(whole(upstream), StreamErrorFormat::OpenAi, vec![lift]);
    result.unwrap();
    assert!(
        out.contains("\"reasoning_content\":\"step 1\""),
        "patched payload not relayed: {out}"
    );
    assert!(
        out.contains("\"content\":\"answer\""),
        "content frame lost: {out}"
    );
}

#[test]
fn sse_copy_done_sentinel_own_event() {
    // go: internal/proxy/sse_done_boundary_test.go::TestSSECopy_DoneSentinelOwnEvent
    // Terminal chunk and `data: [DONE]` arrive back-to-back with no blank line between them.
    let terminal = "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"hy4-flash-free\",\"choices\":[{\"index\":0,\"finish_reason\":\"tool_calls\",\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n";
    for tail in ["data: [DONE]\n\n", "[DONE]\n\n", "data: [DONE]"] {
        let (out, result) = copy(whole(&format!("{terminal}{tail}")));
        result.unwrap();
        assert_eq!(out.matches("data: [DONE]").count(), 1, "{tail:?}: {out:?}");
        assert!(out.contains("\"finish_reason\":\"tool_calls\""), "{out:?}");
        let marker = "\"content\":\"\"}}]}\n\ndata: [DONE]\n\n";
        assert!(
            out.ends_with(marker),
            "sentinel must be a standalone event: {out:?}"
        );
    }
}

#[test]
fn sse_copy_empty_finish_reason_is_not_terminal() {
    // go: internal/proxy/sse_empty_finish_test.go::TestSSECopy_EmptyFinishReasonIsNotTerminal
    let normalize = || -> Vec<Patcher> {
        vec![Box::new(|payload| {
            empty_finish_to_null(payload)
        })]
    };
    for stream in [
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"\"}]}\n\ndata: [DONE]\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"stop_reason\":\"\"}]}\n\ndata: [DONE]\n\n",
    ] {
        let (out, result) = copy_with(whole(stream), StreamErrorFormat::OpenAi, normalize());
        result.unwrap();
        assert!(
            out.contains("\"finish_reason\":null") || out.contains("\"stop_reason\":null"),
            "empty finish_reason must be normalized to null: {out:?}"
        );
        assert_eq!(out.matches(STOP_TERMINAL).count(), 1, "{out:?}");
        assert_eq!(out.matches("data: [DONE]").count(), 1, "{out:?}");
        let (stop, done) = (
            out.find(STOP_TERMINAL).unwrap(),
            out.find("data: [DONE]").unwrap(),
        );
        assert!(stop < done, "terminal must precede [DONE]: {out:?}");
    }

    // The terminal-token scan works on raw bytes, so it must also see the empty string when the
    // frame is split across reads.
    let stream = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"\"}]}\n\ndata: [DONE]\n\n";
    let (out, result) = copy_with(one_byte(stream), StreamErrorFormat::OpenAi, normalize());
    result.unwrap();
    assert!(
        out.contains(STOP_TERMINAL),
        "split read must still inject a terminal: {out:?}"
    );
}

#[test]
fn sse_copy_injected_terminal_reports_tool_calls() {
    // go: internal/proxy/sse_empty_finish_test.go::TestSSECopy_InjectedTerminalReportsToolCalls
    const TOOL_STREAM: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"f\",\"arguments\":\"{}\"}}]}}]}\n\n";
    // The tool-call detector keys on the delta object, never on quoted content.
    const ECHO_STREAM: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"{\\\"tool_calls\\\":[]}\"}}]}\n\n";
    let empty_finish = format!(
        "{TOOL_STREAM}data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"\"}}]}}\n\n"
    );
    let cases: [(&str, &str, &str); 5] = [
        (
            "tool deltas then empty finish then DONE",
            &empty_finish,
            TOOL_CALLS_TERMINAL,
        ),
        (
            "tool deltas then bare DONE",
            TOOL_STREAM,
            TOOL_CALLS_TERMINAL,
        ),
        (
            "no tool deltas then bare DONE",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
            STOP_TERMINAL,
        ),
        (
            "empty tool_calls array then bare DONE",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[]}}]}\n\n",
            STOP_TERMINAL,
        ),
        (
            "escaped tool_calls in content then bare DONE",
            ECHO_STREAM,
            STOP_TERMINAL,
        ),
    ];
    for (name, body, want) in cases {
        let (out, result) = copy(whole(&format!("{body}data: [DONE]\n\n")));
        result.unwrap();
        assert_eq!(out.matches(want).count(), 1, "{name}: {out:?}");
        let other = if want == STOP_TERMINAL {
            TOOL_CALLS_TERMINAL
        } else {
            STOP_TERMINAL
        };
        assert!(
            !out.contains(other),
            "{name}: unexpected terminal {other:?} in {out:?}"
        );
    }
}

#[test]
fn sse_copy_preserves_real_terminal_with_tool_deltas() {
    // go: internal/proxy/sse_empty_finish_test.go::TestSSECopy_PreservesRealTerminalWithToolDeltas
    const TERMINAL: &str =
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let stream = format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{{\"name\":\"f\"}}}}]}}}}]}}\n\n{TERMINAL}data: [DONE]\n\n"
    );
    let (out, result) = copy(whole(&stream));
    result.unwrap();
    // The upstream's own terminal stays the only one, its `stop` read as `tool_calls`.
    assert_eq!(out.matches(r#""finish_reason""#).count(), 1, "{out:?}");
    assert!(out.contains(r#""finish_reason":"tool_calls""#), "{out:?}");
}

#[test]
fn sse_copy_abort_emits_in_band_error_frame() {
    // go: internal/proxy/sse_error_test.go::TestSSECopy_AbortEmitsInBandErrorFrame
    const PARTIAL: &str = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"the answer is\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\" forty-two and\"}}]}\n\n",
    );
    for (name, cause, message, code) in [
        (
            "socket died mid-turn",
            "connection reset by peer",
            "upstream connection lost",
            "upstream_error",
        ),
        (
            "stall watchdog",
            "stream stall timeout",
            "stream stall timeout",
            "gateway_timeout",
        ),
        (
            "context cancellation",
            "context canceled",
            "upstream request aborted",
            "request_aborted",
        ),
    ] {
        let (out, result) = copy(vec![Ok(PARTIAL.as_bytes().to_vec()), Err(cause.to_owned())]);
        assert!(
            result.is_err(),
            "{name}: expected the read error to be reported"
        );
        assert!(
            out.contains("\"content\":\" forty-two and\""),
            "{name}: {out:?}"
        );
        let (got_message, got_code) = error_frame(&out)
            .unwrap_or_else(|| panic!("{name}: no in-band error frame in {out:?}"));
        assert_eq!(
            (got_message.as_str(), got_code.as_str()),
            (message, code),
            "{name}"
        );
        assert!(
            !out.contains("finish_reason"),
            "{name}: abort fabricated a finish_reason: {out:?}"
        );
        assert!(out.ends_with(SSE_DONE_FRAME), "{name}: {out:?}");
    }
}
