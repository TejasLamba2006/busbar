//! internal/proxy/anti_flaky_test.go, zero_content_test.go, empty_success_test.go.

use crate::{
    FlakyReason, empty_success_error, flaky_response_reason, is_degenerate_response,
    is_flaky_response, is_zero_content_response,
};

fn chat_body(text: &str) -> String {
    format!(
        r#"{{"choices":[{{"message":{{"role":"assistant","content":{}}},"finish_reason":"stop"}}]}}"#,
        serde_json::to_string(text).unwrap()
    )
}

#[test]
fn is_flaky_response_empty_bodies() {
    // go: internal/proxy/anti_flaky_test.go::TestIsFlakyResponse_EmptyBodies
    for body in [
        r#"{"choices":[]}"#,
        r#"{"choices":[{"message":{"role":"assistant","content":""},"finish_reason":"incomplete"}]}"#,
        r#"{"choices":[{"message":{"role":"assistant","content":""},"finish_reason":"in_progress"}]}"#,
    ] {
        assert!(
            is_flaky_response(body.as_bytes()),
            "{body} should be flaky (empty)"
        );
    }
}

#[test]
fn is_flaky_response_degenerate_repetition_loops() {
    // go: internal/proxy/anti_flaky_test.go::TestIsFlakyResponse_DegenerateRepetitionLoops
    let cases = [
        ("OK. repeated", "OK.".repeat(40)),
        (
            "OK. repeated no final dot",
            "OK.".repeat(30).trim_end_matches('.').to_owned(),
        ),
        ("single-char run", "a".repeat(48)),
        ("period run", ".".repeat(30)),
        (
            "repeated identical chunks",
            "Error 500: internal error. ".repeat(12),
        ),
        ("repeated sentence", "I cannot help with that. ".repeat(6)),
    ];
    for (name, text) in cases {
        assert!(
            is_flaky_response(chat_body(&text).as_bytes()),
            "{name}: want flaky (degenerate loop)"
        );
    }
}

#[test]
fn is_flaky_response_tool_calls_never_flaky() {
    // go: internal/proxy/anti_flaky_test.go::TestIsFlakyResponse_ToolCallsNeverFlaky
    for body in [
        r#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"call_1","function":{"name":"get_weather","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
        r#"{"choices":[{"message":{"role":"assistant","content":"OK.OK.OK.OK.OK.OK.OK.OK.OK.OK.","tool_calls":[{"id":"call_1","function":{"name":"f","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
    ] {
        assert!(
            !is_flaky_response(body.as_bytes()),
            "{body} should be healthy (tool call)"
        );
    }
}

#[test]
fn is_flaky_response_reasoning_only_never_flaky() {
    // go: internal/proxy/anti_flaky_test.go::TestIsFlakyResponse_ReasoningOnlyNeverFlaky
    for body in [
        r#"{"choices":[{"message":{"role":"assistant","content":"","reasoning_content":"thinking through the problem step by step"},"finish_reason":"stop"}]}"#,
        r#"{"choices":[{"message":{"role":"assistant","reasoning_details":[{"type":"thinking","text":"planning"}]},"finish_reason":"stop"}]}"#,
    ] {
        assert!(
            !is_flaky_response(body.as_bytes()),
            "{body} should be healthy (reasoning-only)"
        );
    }
}

#[test]
fn is_flaky_response_healthy_answers() {
    // go: internal/proxy/anti_flaky_test.go::TestIsFlakyResponse_HealthyAnswers
    for text in ["The capital of France is Paris.", "yes no yes no", "OK OK"] {
        assert!(
            !is_flaky_response(chat_body(text).as_bytes()),
            "{text:?} should be healthy"
        );
    }
}

#[test]
fn is_flaky_response_claude_shapes() {
    // go: internal/proxy/anti_flaky_test.go::TestIsFlakyResponse_ClaudeShapes
    let looped = format!(
        r#"{{"content":[{{"type":"text","text":"{}"}}],"stop_reason":"stop"}}"#,
        "OK.".repeat(20)
    );
    assert!(
        is_flaky_response(looped.as_bytes()),
        "Claude text block repetition loop = healthy, want flaky"
    );
    assert!(!is_flaky_response(
        br#"{"content":[{"type":"text","text":"Hello there."}],"stop_reason":"stop"}"#
    ));
    assert!(!is_flaky_response(
        br#"{"content":[{"type":"tool_use","id":"toolu_1","name":"get_weather","input":{}}],"stop_reason":"tool_use"}"#
    ));
}

#[test]
fn is_flaky_response_unshaped_bodies_pass() {
    // go: internal/proxy/anti_flaky_test.go::TestIsFlakyResponse_UnshapedBodiesPass
    let responses_loop = format!(
        r#"{{"output":[{{"content":[{{"type":"output_text","text":"{}"}}]}}]}}"#,
        "OK.".repeat(20)
    );
    for body in [
        String::new(),
        "not json at all".into(),
        "data: {\"choices\":[]}\n\n".into(),
        responses_loop,
        r#"{"id":"resp_1","status":"completed"}"#.into(),
    ] {
        assert!(
            !is_flaky_response(body.as_bytes()),
            "{body:?}: the verifier must stay silent on shapes it does not inspect"
        );
    }
}

#[test]
fn flaky_response_error_reason() {
    // go: internal/proxy/anti_flaky_test.go::TestFlakyResponseErrorReason
    let empty = flaky_response_reason(br#"{"choices":[]}"#);
    assert_eq!(empty.as_str(), "zero-content");
    assert!(empty.message().contains("zero usable content"));
    let body = format!(
        r#"{{"choices":[{{"message":{{"role":"assistant","content":"{}"}}}}]}}"#,
        "OK.".repeat(20)
    );
    let degenerate = flaky_response_reason(body.as_bytes());
    assert_eq!(degenerate, FlakyReason::Degenerate);
    assert_eq!(degenerate.as_str(), "degenerate-content");
    assert!(degenerate.message().contains("degenerate repeated content"));
    assert!(is_degenerate_response(body.as_bytes()));
}

#[test]
fn is_zero_content_response_table() {
    // go: internal/proxy/zero_content_test.go::TestIsZeroContentResponse
    let cases: &[(&str, &str, bool)] = &[
        ("empty choices", r#"{"choices":[]}"#, true),
        (
            "blank content with finish_reason stop",
            r#"{"choices":[{"message":{"content":""},"finish_reason":"stop"}]}"#,
            false,
        ),
        (
            "blank content with finish_reason length",
            r#"{"choices":[{"message":{"content":""},"finish_reason":"length"}]}"#,
            false,
        ),
        (
            "in_progress is zero content",
            r#"{"choices":[{"message":{"content":""},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "incomplete is zero content",
            r#"{"choices":[{"message":{"content":""},"finish_reason":"incomplete"}]}"#,
            true,
        ),
        (
            "no finish reason with blank content is zero content",
            r#"{"choices":[{"message":{"content":""}}]}"#,
            true,
        ),
        (
            "tool_calls present",
            r#"{"choices":[{"message":{"content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"search"}}]},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "function_call present",
            r#"{"choices":[{"message":{"content":"","function_call":{"name":"search","arguments":"{}"}},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "reasoning_content present",
            r#"{"choices":[{"message":{"content":"","reasoning_content":"thought process"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "reasoning_details present",
            r#"{"choices":[{"message":{"content":"","reasoning_details":[{"type":"reasoning.text","text":"thought"}]},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "empty reasoning_details stays zero content",
            r#"{"choices":[{"message":{"content":"","reasoning_details":[]},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "content text present",
            r#"{"choices":[{"message":{"content":"Hello world"},"finish_reason":"stop"}]}"#,
            false,
        ),
        (
            "Anthropic text block",
            r#"{"content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn"}"#,
            false,
        ),
        (
            "Anthropic tool_use block",
            r#"{"content":[{"type":"tool_use","id":"toolu_1","name":"bash"}],"stop_reason":"in_progress"}"#,
            false,
        ),
        (
            "Anthropic thinking block",
            r#"{"content":[{"type":"thinking","thinking":"reasoning step"}],"stop_reason":"in_progress"}"#,
            false,
        ),
        (
            "Anthropic empty content max_tokens",
            r#"{"content":[],"stop_reason":"max_tokens"}"#,
            false,
        ),
        (
            "Anthropic empty content no stop_reason",
            r#"{"content":[]}"#,
            true,
        ),
        (
            "Anthropic empty content in_progress",
            r#"{"content":[],"stop_reason":"in_progress"}"#,
            true,
        ),
        (
            "Anthropic empty content incomplete",
            r#"{"content":[],"stop_reason":"incomplete"}"#,
            true,
        ),
        (
            "array reasoning_content counts as no reasoning",
            r#"{"choices":[{"message":{"content":"","reasoning_content":[{"type":"text","text":"thinking"}]},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "numeric finish_reason is not normal finish",
            r#"{"choices":[{"message":{"content":""},"finish_reason":5}]}"#,
            true,
        ),
        (
            "empty object function_call counts as tool call",
            r#"{"choices":[{"message":{"content":"","function_call":{}},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "message preferred over delta",
            r#"{"choices":[{"message":{"content":""},"delta":{"content":"text in delta"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "falsy empty-string message falls through to delta",
            r#"{"choices":[{"message":"","delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "falsy false message falls through to delta",
            r#"{"choices":[{"message":false,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "falsy zero message falls through to delta",
            r#"{"choices":[{"message":0,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "falsy negative-zero message falls through to delta",
            r#"{"choices":[{"message":-0,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "falsy message falls through to a delta with tool_calls",
            r#"{"choices":[{"message":0,"delta":{"tool_calls":[{"id":"call_1","function":{"name":"search"}}]},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "absent message falls through to delta",
            r#"{"choices":[{"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "null message falls through to delta",
            r#"{"choices":[{"message":null,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "falsy message with no delta is zero content",
            r#"{"choices":[{"message":"","finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "falsy message with a normal finish and no delta",
            r#"{"choices":[{"message":false,"finish_reason":"stop"}]}"#,
            false,
        ),
        (
            "empty-array message is truthy",
            r#"{"choices":[{"message":[],"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "non-empty string message is truthy",
            r#"{"choices":[{"message":"0","delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "true message is truthy",
            r#"{"choices":[{"message":true,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "non-zero number message is truthy",
            r#"{"choices":[{"message":1,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "number overflowing to infinity",
            r#"{"choices":[{"message":1e400,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "negative number overflowing to infinity",
            r#"{"choices":[{"message":-1e400,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "number overflowing past the float64 ceiling",
            r#"{"choices":[{"message":1e309,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "number underflowing to zero falls through",
            r#"{"choices":[{"message":1e-400,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "integer too large for float64",
            r#"{"choices":[{"message":123456789012345678901234567890,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "zero written as a decimal",
            r#"{"choices":[{"message":0.0,"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        (
            "empty-object message is truthy",
            r#"{"choices":[{"message":{},"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "object message with an out-of-range number",
            r#"{"choices":[{"message":{"tokens":1e400},"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            true,
        ),
        (
            "object message with content and an out-of-range number",
            r#"{"choices":[{"message":{"content":"x","t":1e400},"delta":{"content":"d"},"finish_reason":"in_progress"}]}"#,
            false,
        ),
        ("a non-JSON body", "upstream error 500", false),
        ("empty body", "", false),
    ];
    for (name, body, want) in cases {
        assert_eq!(is_zero_content_response(body.as_bytes()), *want, "{name}");
    }
}

#[test]
fn empty_upstream_error() {
    // go: internal/proxy/empty_success_test.go::TestEmptyUpstreamError
    let cases: &[(&str, &str, bool)] = &[
        ("blank body", "", true),
        ("whitespace only body", "  \n\t ", true),
        (
            "html error page served with 200",
            "<!DOCTYPE html><html><body>502 Bad Gateway</body></html>",
            true,
        ),
        ("bare text", "upstream unavailable", true),
        (
            "truncated json",
            r#"{"choices":[{"message":{"content":"hi""#,
            true,
        ),
        ("empty choices", r#"{"choices":[]}"#, true),
        (
            "choice with no content",
            r#"{"choices":[{"message":{"content":""},"finish_reason":"stop"}]}"#,
            true,
        ),
        ("empty responses output", r#"{"output":[]}"#, true),
        (
            "error envelope served with 200",
            r#"{"error":{"message":"upstream overloaded","type":"server_error"}}"#,
            true,
        ),
        (
            "error envelope with a null message",
            r#"{"error":{"message":null},"choices":[]}"#,
            true,
        ),
        (
            "content plus tool calls is an answer",
            r#"{"choices":[{"message":{"content":"","tool_calls":[{"id":"1"}]}}]}"#,
            false,
        ),
        (
            "content plus reasoning is an answer",
            r#"{"choices":[{"message":{"content":"","reasoning_content":"step"}}]}"#,
            false,
        ),
        (
            "reasoning_details is an answer",
            r#"{"choices":[{"message":{"content":"","reasoning_details":[{"type":"reasoning.text","text":"step"}]}}]}"#,
            false,
        ),
        (
            "empty reasoning_details is not an answer",
            r#"{"choices":[{"message":{"content":"","reasoning_details":[]}}]}"#,
            true,
        ),
        (
            "refusal is an answer",
            r#"{"choices":[{"message":{"content":"","refusal":"cannot help"}}]}"#,
            false,
        ),
        (
            "chat cut off by max_tokens with no text",
            r#"{"choices":[{"message":{"role":"assistant","content":null},"finish_reason":"length"}]}"#,
            false,
        ),
        (
            "chat cut off by max_tokens with blank text",
            r#"{"choices":[{"message":{"content":""},"finish_reason":"length"}]}"#,
            false,
        ),
        (
            "claude cut off by max_tokens with no blocks",
            r#"{"content":[],"stop_reason":"max_tokens"}"#,
            false,
        ),
        (
            "claude ended its turn with no blocks",
            r#"{"content":[],"stop_reason":"end_turn"}"#,
            true,
        ),
        (
            "other finish reasons with no content",
            r#"{"choices":[{"message":{"content":null},"finish_reason":"content_filter"}]}"#,
            true,
        ),
        (
            "a length finish on an empty choices array",
            r#"{"choices":[],"finish_reason":"length"}"#,
            true,
        ),
        (
            "plain content is an answer",
            r#"{"choices":[{"message":{"role":"assistant","content":"hello"}}]}"#,
            false,
        ),
        (
            "claude messages shape",
            r#"{"content":[{"type":"text","text":"hello"}]}"#,
            false,
        ),
        (
            "responses output with a message",
            r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}]}"#,
            false,
        ),
        (
            "responses completed with output",
            r#"{"status":"completed","output":[{"type":"message"}]}"#,
            false,
        ),
        (
            "error field explicitly null",
            r#"{"error":null,"choices":[{"message":{"content":"hello"}}]}"#,
            false,
        ),
        (
            "an unfolded event stream is left to the caller",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n",
            false,
        ),
    ];
    for (name, body, want_fail) in cases {
        let got = crate::completion::empty_upstream_error(body.as_bytes());
        match (want_fail, got) {
            (false, None) => {}
            (false, Some(failure)) => panic!("{name}: got {failure:?}, want no failure"),
            (true, None) => panic!("{name}: want a failure"),
            (true, Some((status, message))) => {
                assert_eq!(
                    status, 502,
                    "{name}: status must be 502 so fallback retries"
                );
                assert!(message.contains("upstream"), "{name}: {message}");
            }
        }
    }
    assert_eq!(
        empty_success_error(b"<html></html>").as_deref(),
        Some("upstream returned an HTML error page instead of a completion with status 200")
    );
}

#[test]
fn empty_upstream_error_lenient_about_provider_bodies() {
    // go: internal/proxy/empty_success_test.go::TestEmptyUpstreamError_LenientAboutProviderBodies
    let cases: &[(&str, &[u8])] = &[
        (
            "repeated member name in the message",
            br#"{"choices":[{"message":{"content":"hi","content":"there"}}]}"#,
        ),
        (
            "repeated member name at the envelope",
            br#"{"choices":[],"choices":[{"message":{"content":"hi"}}]}"#,
        ),
        (
            "invalid utf-8 in the content",
            b"{\"choices\":[{\"message\":{\"content\":\"caf\xc3\xa9 \xff\"}}]}",
        ),
        (
            "unpaired surrogate escape",
            br#"{"choices":[{"message":{"content":"ok \ud83d"}}]}"#,
        ),
        (
            "envelope key spelled with different casing",
            br#"{"Choices":[{"Message":{"Content":"hi"}}]}"#,
        ),
    ];
    for (name, body) in cases {
        assert_eq!(
            empty_success_error(body),
            None,
            "{name}: the body carries an answer"
        );
    }
}

#[test]
fn looks_like_sse() {
    // go: internal/proxy/empty_success_test.go::TestLooksLikeSSE
    for (name, body, want) in [
        ("data frame", "data: {}\n\n", true),
        ("event frame", "event: error\ndata: {}\n\n", true),
        ("leading blank lines", "\n\n  data: {}\n\n", true),
        ("json document", r#"{"choices":[]}"#, false),
        ("html page", "<html></html>", false),
        ("empty", "", false),
    ] {
        assert_eq!(
            crate::zero_content::looks_like_sse(body.as_bytes()),
            want,
            "{name}"
        );
    }
}

#[test]
fn empty_upstream_error_error_envelope_keeps_upstream_status() {
    // go: internal/proxy/empty_success_test.go::TestEmptyUpstreamError_ErrorEnvelopeKeepsUpstreamStatus
    for (name, body, want) in [
        (
            "numeric status is forwarded",
            r#"{"error":{"status":429,"message":"rate limited"}}"#,
            429,
        ),
        (
            "status as string is forwarded",
            r#"{"error":{"status":"503","message":"overloaded"}}"#,
            503,
        ),
        (
            "code field is not read as a status",
            r#"{"error":{"code":404,"message":"model not found"}}"#,
            502,
        ),
        (
            "non-error status falls back to 502",
            r#"{"error":{"status":200,"message":"odd"}}"#,
            502,
        ),
        (
            "non-numeric status falls back to 502",
            r#"{"error":{"status":"upstream is sad","message":"odd"}}"#,
            502,
        ),
        (
            "missing status falls back to 502",
            r#"{"error":{"message":"no status given"}}"#,
            502,
        ),
        (
            "null status falls back to 502",
            r#"{"error":{"status":null,"message":"null status"}}"#,
            502,
        ),
    ] {
        let (status, _) = crate::completion::empty_upstream_error(body.as_bytes())
            .unwrap_or_else(|| panic!("{name}: want failure"));
        assert_eq!(status, want, "{name}");
    }
}
