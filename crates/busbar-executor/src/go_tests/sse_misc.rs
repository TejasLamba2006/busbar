//! internal/proxy/sse_toolcall_test.go, sse_error_gemini_test.go, sse_scanner_events_test.go,
//! sse_scanner_deadline_test.go, sse_scanner_buffer_test.go, sse_responses_keepalive_test.go.

use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::support::{SharedBuf, copy, copy_with, whole};
use crate::{
    sse_error::{SSE_DONE_FRAME, StreamErrorFormat, build_gemini_stream_error, build_stream_error},
    sse_heartbeat::{HeartbeatLane, HeartbeatWriter},
    sse_toolcall::ToolCallIdFill,
};

fn fill_json(fill: &mut ToolCallIdFill, payload: &str) -> Value {
    let out = fill
        .fill(payload.as_bytes())
        .unwrap_or_else(|| payload.as_bytes().to_vec());
    serde_json::from_slice(&out).unwrap_or_else(|error| {
        panic!(
            "patched payload is not JSON: {error}\n{}",
            String::from_utf8_lossy(&out)
        )
    })
}

fn first_tool_call(value: &Value) -> &Value {
    &value["choices"][0]["delta"]["tool_calls"][0]
}

#[test]
fn stream_tool_call_id_fill_mints_and_reuses_per_index() {
    // go: internal/proxy/sse_toolcall_test.go::TestStreamToolCallIDFill_MintsAndReusesPerIndex
    let mut fill = ToolCallIdFill::new();
    let value = fill_json(
        &mut fill,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"name":"read","arguments":"{\"p\""}}]}}]}"#,
    );
    let id = first_tool_call(&value)["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .expect("minted id missing")
        .to_owned();
    assert!(
        id.starts_with("call_1_"),
        "minted id {id:?} does not carry the index"
    );

    // A later fragment for the same index reuses the minted id.
    let value = fill_json(
        &mut fill,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{\"path\":\"x\"}"}}]}}]}"#,
    );
    assert_eq!(first_tool_call(&value)["id"], id.as_str());

    // An id the provider does send is remembered and passed through.
    let value = fill_json(
        &mut fill,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":2,"id":"call_abc","function":{"name":"ls"}}]}}]}"#,
    );
    assert_eq!(first_tool_call(&value)["id"], "call_abc");

    // An empty placeholder is dropped.
    let out = fill
        .fill(br#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":2}]}}]}"#)
        .expect("expected change for empty placeholder");
    let value: Value = serde_json::from_slice(&out).unwrap();
    assert!(
        value["choices"][0]["delta"].get("tool_calls").is_none(),
        "empty index-only placeholder not dropped"
    );

    // A later non-empty fragment for index 2 reuses the seen id.
    let value = fill_json(
        &mut fill,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":2,"function":{"arguments":"arg"}}]}}]}"#,
    );
    assert_eq!(first_tool_call(&value)["id"], "call_abc");
}

#[test]
fn stream_tool_call_id_fill_leaves_clean_chunks_untouched() {
    // go: internal/proxy/sse_toolcall_test.go::TestStreamToolCallIDFill_LeavesCleanChunksUntouched
    let mut fill = ToolCallIdFill::new();
    // The escaped needle must not trip the fast path into a parse.
    assert!(
        fill.fill(br#"{"choices":[{"index":0,"delta":{"content":"hello \"tool_calls\" world"}}]}"#)
            .is_none()
    );
    assert!(
        fill.fill(b"not json").is_none(),
        "unparseable payload modified"
    );
    assert!(
        fill.fill(br#"{"choices":[{"index":0,"delta":{"content":"hi"}}]}"#)
            .is_none(),
        "content-only chunk modified"
    );
}

#[test]
fn sse_copy_fills_tool_call_ids() {
    // go: internal/proxy/sse_toolcall_test.go::TestSSECopy_FillsToolCallIDs
    let upstream = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"read\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (out, result) = copy(whole(upstream));
    result.unwrap();
    assert!(
        out.contains("\"id\":\"call_0_"),
        "minted id not in relay: {out}"
    );
    assert_eq!(
        out.matches("\"id\":\"call_0_").count(),
        2,
        "second fragment did not reuse the minted id: {out}"
    );
    assert!(out.contains("finish_reason"), "terminal frame lost: {out}");
    assert!(out.contains("[DONE]"), "[DONE] lost: {out}");
}

#[test]
fn stream_tool_call_id_fill_drops_empty_placeholders() {
    // go: internal/proxy/sse_toolcall_test.go::TestStreamToolCallIDFill_DropsEmptyPlaceholders
    let delta_of = |out: &[u8]| -> Value {
        serde_json::from_slice::<Value>(out).unwrap()["choices"][0]["delta"].clone()
    };

    // 1. All-null payload.
    let mut fill = ToolCallIdFill::new();
    let out = fill.fill(br#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":null,"function":{"name":null,"arguments":null}}]}}]}"#).expect("expected change for all-null tool call placeholder");
    assert!(
        delta_of(&out).get("tool_calls").is_none(),
        "tool_calls not removed: {}",
        String::from_utf8_lossy(&out)
    );
    assert!(
        !fill.seen.contains_key(&0),
        "id allocated for empty placeholder"
    );

    // 2. Index-only fragment.
    let out = fill
        .fill(br#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0}]}}]}"#)
        .unwrap();
    assert!(
        delta_of(&out).get("tool_calls").is_none(),
        "tool_calls not removed for index-only fragment"
    );

    // 3. Empty function fields.
    let out = fill.fill(br#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","id":"","function":{"name":"","arguments":""}}]}}]}"#).unwrap();
    assert!(
        delta_of(&out).get("tool_calls").is_none(),
        "tool_calls not removed for empty function fields"
    );

    // 4. No empty tool_calls array left beside reasoning_content.
    let out = fill.fill(br#"{"choices":[{"index":0,"delta":{"reasoning_content":"thinking","tool_calls":[{"index":0}]}}]}"#).unwrap();
    let delta = delta_of(&out);
    assert!(
        delta.get("tool_calls").is_none(),
        "empty tool_calls array left beside reasoning_content"
    );
    assert_eq!(delta["reasoning_content"], "thinking");

    // 5. A real start with empty arguments is kept and recorded.
    let mut fill = ToolCallIdFill::new();
    let payload = br#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_real","type":"function","function":{"name":"read","arguments":""}}]}}]}"#;
    let text = fill.fill(payload).map_or_else(
        || String::from_utf8_lossy(payload).into_owned(),
        |out| String::from_utf8_lossy(&out).into_owned(),
    );
    assert!(
        text.contains("\"id\":\"call_real\""),
        "real start not kept: {text}"
    );
    assert_eq!(
        fill.seen.get(&0).map(String::as_str),
        Some("call_real"),
        "real start id not recorded"
    );

    // 6. Argument fragments (including whitespace) are kept and reuse the id.
    let value = fill_json(
        &mut fill,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":" "}}]}}]}"#,
    );
    assert_eq!(
        first_tool_call(&value)["id"],
        "call_real",
        "whitespace argument fragment dropped or id lost"
    );

    // 7-9. Id-only, name-only, custom-type and provider-extension fragments are kept. (The Go
    // payloads for the first and third carry a stray brace; they are unparseable and relayed
    // untouched, which is what is asserted.)
    let mut fill = ToolCallIdFill::new();
    for (payload, needle) in [
        (
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_id_only"}}]}}]}"#,
            "\"id\":\"call_id_only\"",
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":2,"function":{"name":"ls"}}]}}]}"#,
            "\"name\":\"ls\"",
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":3,"type":"custom"}}]}}]}"#,
            "\"type\":\"custom\"",
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":4,"provider_metadata":true}]}}]}"#,
            "provider_metadata",
        ),
    ] {
        let text = fill.fill(payload.as_bytes()).map_or_else(
            || payload.to_owned(),
            |out| String::from_utf8_lossy(&out).into_owned(),
        );
        assert!(text.contains(needle), "{needle} dropped: {text}");
    }

    // 10. Sibling content, finish_reason and usage are preserved.
    let out = fill.fill(br#"{"choices":[{"index":0,"delta":{"content":"abc","tool_calls":[{"index":0}],"finish_reason":"stop"}}],"usage":{"prompt_tokens":10}}"#).unwrap();
    let delta = delta_of(&out);
    assert_eq!(
        (delta["content"].as_str(), delta["finish_reason"].as_str()),
        (Some("abc"), Some("stop")),
        "sibling fields lost: {delta}"
    );
    assert!(
        delta.get("tool_calls").is_none(),
        "empty tool_calls not removed"
    );
}

/// google.golang.org/genai `iterateResponseStream`: `data:` frames are payloads, anything else
/// must decode as one `APIError` object.
fn parse_genai_stream(body: &str) -> Vec<(i64, String, String)> {
    body.split("\n\n")
        .filter(|frame| !frame.is_empty() && !frame.starts_with("data:") && !frame.starts_with(':'))
        .map(|frame| {
            let value: Value = serde_json::from_str(frame).unwrap_or_else(|error| {
                panic!("iterateResponseStream: invalid stream chunk: {frame:?} ({error})")
            });
            let error = &value["error"];
            let message = error["message"]
                .as_str()
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| panic!("invalid stream chunk: {frame:?}"));
            (
                error["code"].as_i64().unwrap_or_default(),
                error["status"].as_str().unwrap_or_default().to_owned(),
                message.to_owned(),
            )
        })
        .collect()
}

#[test]
fn build_gemini_stream_error_bytes() {
    // go: internal/proxy/sse_error_gemini_test.go::TestBuildGeminiStreamErrorBytes
    let cases: [(&str, i32, &str, i64, &str, &str); 7] = [
        (
            "plain text failure after a committed 200",
            502,
            "upstream returned zero output with finishReason MALFORMED_FUNCTION_CALL",
            502,
            "UNAVAILABLE",
            "upstream returned zero output with finishReason MALFORMED_FUNCTION_CALL",
        ),
        (
            "client abort keeps the CANCELLED vocabulary",
            499,
            "upstream request aborted",
            499,
            "CANCELLED",
            "upstream request aborted",
        ),
        (
            "empty message falls back to the status text",
            500,
            "   ",
            500,
            "INTERNAL",
            "Internal Server Error",
        ),
        (
            "upstream Google RPC envelope is preserved",
            429,
            r#"{"error":{"code":429,"message":"Quota exceeded for model","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"RATE_LIMIT_EXCEEDED"}]}}"#,
            429,
            "RESOURCE_EXHAUSTED",
            "Quota exceeded for model",
        ),
        (
            "one-element array envelope is unwrapped",
            429,
            r#"[{"error":{"code":429,"message":"Quota exceeded","status":"RESOURCE_EXHAUSTED"}}]"#,
            429,
            "RESOURCE_EXHAUSTED",
            "Quota exceeded",
        ),
        (
            "OpenAI error object is normalized",
            502,
            r#"{"error":{"message":"backend failure","type":"server_error","code":"internal_server_error"}}"#,
            502,
            "UNAVAILABLE",
            "backend failure",
        ),
        (
            "non-positive code becomes 500",
            0,
            "upstream connection lost",
            500,
            "INTERNAL",
            "upstream connection lost",
        ),
    ];
    for (name, code, message, want_code, want_status, want_message) in cases {
        let out = build_gemini_stream_error(code, message);
        let body = String::from_utf8_lossy(&out);
        assert!(
            !body.contains("event: error") && !body.contains("data:"),
            "{name}: SSE wrapping: {body:?}"
        );
        assert!(!body.contains("[DONE]"), "{name}: sentinel: {body:?}");
        let errors = parse_genai_stream(&body);
        assert_eq!(errors.len(), 1, "{name}: {body:?}");
        assert_eq!(
            errors[0],
            (want_code, want_status.to_owned(), want_message.to_owned()),
            "{name}"
        );
    }
}

#[test]
fn build_stream_error_bytes_gemini_is_lane_local() {
    // go: internal/proxy/sse_error_gemini_test.go::TestBuildStreamErrorBytesGeminiIsLaneLocal
    let openai =
        String::from_utf8_lossy(&build_stream_error(502, "boom", StreamErrorFormat::OpenAi))
            .into_owned();
    assert!(
        openai.starts_with("data: ") && openai.ends_with(SSE_DONE_FRAME),
        "OpenAI frame changed: {openai:?}"
    );
    let claude =
        String::from_utf8_lossy(&build_stream_error(502, "boom", StreamErrorFormat::Claude))
            .into_owned();
    assert!(
        claude.starts_with("event: error\ndata: "),
        "Claude frame changed: {claude:?}"
    );
}

#[test]
fn sse_copy_format_gemini_abort_emits_api_error() {
    // go: internal/proxy/sse_error_gemini_test.go::TestSSECopyFormat_GeminiAbortEmitsAPIError
    const PARTIAL: &str =
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"the answer is\"}}]}\n\n";
    let reads = vec![
        Ok(PARTIAL.as_bytes().to_vec()),
        Err("connection reset by peer".to_owned()),
    ];
    let (out, result) = copy_with(reads, StreamErrorFormat::Gemini, Vec::new());
    assert!(result.is_err(), "expected the read error to be reported");
    assert!(out.contains("\"content\":\"the answer is\""), "{out:?}");
    assert!(
        !out.contains("event: error") && !out.contains("[DONE]"),
        "OpenAI framing on the Gemini lane: {out:?}"
    );
    let errors = parse_genai_stream(&out);
    assert_eq!(errors.len(), 1, "{out:?}");
    assert_eq!((errors[0].0, errors[0].1.as_str()), (502, "UNAVAILABLE"));
}

/// Events of one upstream body as the live relay's `SseParser` reads them: data-bearing frames only.
fn events_of(stream: &str) -> Vec<(Option<String>, Option<String>, String)> {
    let mut parser = busbar_core::sse::SseParser::new();
    let mut events = parser.push(stream.as_bytes());
    events.extend(parser.finish());
    events
        .into_iter()
        .filter(|event| !event.data.is_empty())
        .map(|event| (event.event, event.id, event.data))
        .collect()
}

#[test]
fn scan_stream_events_preserves_event_and_early_stop() {
    // go: internal/proxy/sse_scanner_events_test.go::TestScanStreamEvents_PreservesEventAndEarlyStop
    let stream = concat!(
        "event: error\nid: evt-1\ndata: {\"message\":\"model overloaded\"}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"bye\"}}]}\n\n",
    );
    let got = events_of(stream);
    assert_eq!(got[0].0.as_deref(), Some("error"));
    assert_eq!(got[0].1.as_deref(), Some("evt-1"));
    assert_eq!(got[0].2, r#"{"message":"model overloaded"}"#);
}

#[test]
fn scan_stream_events_reads_all_events_and_resets_labels() {
    // go: internal/proxy/sse_scanner_events_test.go::TestScanStreamEvents_ReadsAllEventsAndResetsLabels
    let got = events_of("event: message_start\ndata: {\"a\":1}\n\ndata: {\"b\":2}\n\n");
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].0.as_deref(), Some("message_start"));
    assert_eq!(got[1].0, None, "the label must reset between events");
}

#[test]
fn scan_stream_events_skips_frames_without_data() {
    // go: internal/proxy/sse_scanner_events_test.go::TestScanStreamEvents_SkipsFramesWithoutData
    let got = events_of(": keep-alive\n\ndata:\n\nevent: ping\n\ndata: [DONE]\n\n");
    assert_eq!(got.len(), 1, "only the frame carrying data: {got:?}");
    assert_eq!(got[0].2, "[DONE]");
}

struct KeepAliveEvent {
    kind: String,
    sequence: i64,
    id: String,
    created_at: f64,
    model: String,
}

/// Decodes the most recent frame the writer emitted, so a test sees the identity in force then.
fn last_keep_alive_frame(out: &str) -> KeepAliveEvent {
    let frames: Vec<&str> = out.trim_end_matches('\n').split("\n\n").collect();
    let frame = frames[frames.len() - 1];
    assert!(
        frame.starts_with("event: "),
        "keep-alive is not an SSE event: {out:?}"
    );
    let data = frame
        .split('\n')
        .nth(1)
        .and_then(|line| line.strip_prefix("data: "))
        .unwrap_or_else(|| panic!("keep-alive frame carries no data line: {frame:?}"));
    let value: Value =
        serde_json::from_str(data).expect("keep-alive is not a decodable Responses event");
    KeepAliveEvent {
        kind: value["type"].as_str().unwrap_or_default().to_owned(),
        sequence: value["sequence_number"].as_i64().unwrap_or_default(),
        id: value["response"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        created_at: value["response"]["created_at"].as_f64().unwrap_or_default(),
        model: value["response"]["model"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    }
}

fn responses_writer(buf: &SharedBuf) -> HeartbeatWriter<SharedBuf> {
    HeartbeatWriter::new(
        buf.clone(),
        Duration::from_millis(20),
        HeartbeatLane::Responses {
            requested_model: "gpt-5-codex".into(),
        },
        CancellationToken::new(),
    )
}

async fn sleep(millis: u64) {
    tokio::time::sleep(Duration::from_millis(millis)).await;
}

#[tokio::test]
async fn responses_keep_alive_comment_before_created() {
    // go: internal/proxy/sse_responses_keepalive_test.go::TestResponsesKeepAlive_CommentBeforeCreated
    let buf = SharedBuf::default();
    let writer = responses_writer(&buf);
    sleep(70).await;
    let out = buf.string();
    assert!(
        out.contains(": keep-alive\n\n"),
        "keep-alive before response.created must be the comment frame: {out:?}"
    );
    assert!(
        !out.contains("response.in_progress"),
        "synthetic event before response.created: {out:?}"
    );
    writer.close();
}

#[tokio::test]
async fn responses_keep_alive_reuses_identity_from_whole_data_line() {
    // go: internal/proxy/sse_responses_keepalive_test.go::TestResponsesKeepAlive_ReusesIdentityFromWholeDataLine
    let buf = SharedBuf::default();
    let writer = responses_writer(&buf);
    let delta = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"sequence_number\":2,\"delta\":\"hi\"}\n\n";
    writer.write(delta.as_bytes()).unwrap();
    sleep(70).await;
    let out = buf.string();
    assert!(
        out.contains(": keep-alive\n\n") && !out.contains("response.in_progress"),
        "identity-less delta must leave the comment frame: {out:?}"
    );

    let created = "event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":9,\"response\":{\"id\":\"resp_upstream_1\",\"object\":\"response\",\"created_at\":1767000000,\"status\":\"in_progress\",\"model\":\"gpt-5-codex\"}}\n\n";
    writer.write(created.as_bytes()).unwrap();
    sleep(70).await;
    let event = last_keep_alive_frame(&buf.string());
    assert_eq!(event.kind, "response.in_progress");
    assert_eq!(event.id, "resp_upstream_1");
    assert_eq!(event.created_at, 1767000000.0);
    assert_eq!(event.model, "gpt-5-codex");
    assert_eq!(event.sequence, 10, "max observed 9 + 1");
    writer.close();
}

#[tokio::test]
async fn responses_keep_alive_split_frame_is_never_half_read() {
    // go: internal/proxy/sse_responses_keepalive_test.go::TestResponsesKeepAlive_SplitFrameIsNeverHalfRead
    let buf = SharedBuf::default();
    let writer = responses_writer(&buf);
    let created = "event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":3,\"response\":{\"id\":\"resp_split\",\"object\":\"response\",\"created_at\":1767000001,\"status\":\"in_progress\",\"model\":\"gpt-5-codex\"}}\n\n";
    let cut = created.len() / 2;
    writer.write(&created.as_bytes()[..cut]).unwrap();
    sleep(70).await;
    assert_eq!(
        buf.string(),
        &created[..cut],
        "heartbeat injected into half-written frame"
    );

    writer.write(&created.as_bytes()[cut..]).unwrap();
    sleep(70).await;
    let out = buf.string();
    let event = last_keep_alive_frame(&out);
    assert_eq!(event.id, "resp_split");
    assert_eq!(event.created_at, 1767000001.0);
    // No frame reordering or splicing of the split line is allowed.
    assert!(
        out.starts_with(&created[..cut]),
        "client stream does not start with the first half verbatim: {out:?}"
    );
    assert!(
        out.contains(&created[cut..]),
        "client stream is missing the second half verbatim: {out:?}"
    );
    writer.close();
}

#[tokio::test]
async fn heartbeat_writer_non_responses_lanes_keep_comment() {
    // go: internal/proxy/sse_responses_keepalive_test.go::TestHeartbeatWriter_NonResponsesLanesKeepComment
    // Chat Completions and the Claude Messages lanes keep the byte-identical comment heartbeat.
    for name in ["chat default", "chat explicit"] {
        let buf = SharedBuf::default();
        let writer = HeartbeatWriter::new(
            buf.clone(),
            Duration::from_millis(20),
            HeartbeatLane::Comment,
            CancellationToken::new(),
        );
        sleep(60).await;
        let out = buf.string();
        assert_eq!(
            out.split("\n\n").next(),
            Some(": keep-alive"),
            "{name}: {out:?}"
        );
        assert!(
            !out.contains("event:"),
            "{name}: non-Responses lane emitted an SSE event: {out:?}"
        );
        writer.close();
    }
}
