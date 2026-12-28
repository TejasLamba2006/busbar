//! internal/proxy/sse_inband_test.go, sse_inband_quota_test.go, sse_inband_responses_test.go.

use busbar_core::Error;

use super::support::{copy, error_frame, whole};
use crate::{
    sse_copy::SseCopyError,
    sse_error::SSE_DONE_FRAME,
    sse_inband::{
        INBAND_STREAM_ERROR_MESSAGE, detect_inband_error, inband_billing_quota_code,
        is_event_error_line,
    },
};

/// The exact in-band error event OpenRouter relayed for its dead Stealth downstream: HTTP 200,
/// an empty choices array, and the failure inside `error`.
const STEALTH_ERROR_LINE: &str = r#"data: {"id":"gen-1791132819-r2vSMPOQN6gHjNzP3jCk","object":"chat.completion.chunk","created":1791132819,"model":"stealth/space-bunny-alpha","provider":"Stealth","choices":[],"error":{"code":502,"message":"JSON error injected into SSE stream","metadata":{"error_type":"provider_unavailable"}}}"#;

#[test]
fn detect_inband_sse_error() {
    // go: internal/proxy/sse_inband_test.go::TestDetectInbandSSEError
    let found: [(&str, &str, u16, &str); 9] = [
        (
            "OpenRouter Stealth provider_unavailable chunk fails the turn",
            STEALTH_ERROR_LINE,
            502,
            "JSON error injected into SSE stream",
        ),
        (
            "Claude error event payload fails the turn",
            r#"data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            502,
            "Overloaded",
        ),
        (
            "string error payload fails the turn",
            r#"data: {"error":"upstream overloaded"}"#,
            502,
            "upstream overloaded",
        ),
        (
            "numeric string code is honored",
            r#"data: {"error":{"code":"503","message":"busy"}}"#,
            503,
            "busy",
        ),
        (
            "status key backs up a missing code",
            r#"data: {"error":{"status":429,"message":"slow down"}}"#,
            429,
            "slow down",
        ),
        (
            "non-numeric code falls back to 502",
            r#"data: {"error":{"code":"upstream_error","message":"bad gateway"}}"#,
            502,
            "bad gateway",
        ),
        (
            "bare JSON error without data prefix still fails",
            r#"{"error":{"message":"bare envelope"}}"#,
            502,
            "bare envelope",
        ),
        (
            "type:error event without an error object fails the turn",
            r#"data: {"type":"error","code":500,"message":"upstream failed"}"#,
            500,
            "upstream failed",
        ),
        (
            "type:error event without detail falls back to 502",
            r#"data: {"type":"error"}"#,
            502,
            "upstream event stream carried an error",
        ),
    ];
    for (name, line, want_code, want_message) in found {
        let (code, message) = detect_inband_error(line.as_bytes())
            .unwrap_or_else(|| panic!("{name}: found = false, want true"));
        assert_eq!(code, want_code, "{name}");
        assert!(message.contains(want_message), "{name}: {message:?}");
        assert!(
            message.starts_with(INBAND_STREAM_ERROR_MESSAGE),
            "{name}: {message:?}"
        );
    }
    for (name, line) in [
        (
            "normal typed event passes through",
            r#"data: {"type":"message_start","message":{"role":"assistant"}}"#,
        ),
        ("DONE sentinel is not an error", "data: [DONE]"),
        (
            "normal content delta passes through",
            r#"data: {"choices":[{"delta":{"content":"hello"}}]}"#,
        ),
        (
            "content mentioning the word error passes through",
            r#"data: {"choices":[{"delta":{"content":"there was an \"error\": null in the log"}}]}"#,
        ),
        (
            "null error passes through",
            r#"data: {"choices":[],"error":null}"#,
        ),
        ("heartbeat comment passes through", ": keep-alive"),
        ("event label alone carries no payload", "event: error"),
        ("non-JSON data passes through", "data: hello"),
        ("empty line passes through", ""),
        (
            "unparseable body with an error key passes through",
            r#"data: {"error":"#,
        ),
    ] {
        assert_eq!(detect_inband_error(line.as_bytes()), None, "{name}");
    }
}

#[test]
fn detect_inband_sse_error_lenient_about_provider_frames() {
    // go: internal/proxy/sse_inband_test.go::TestDetectInbandSSEError_LenientAboutProviderFrames
    // A provider that injects an error into a stream must have that error seen, even when the
    // frame repeats a member name, carries invalid UTF-8 or an unpaired surrogate escape.
    let frames: [(&str, Vec<u8>); 4] = [
        (
            "repeated member name beside the error",
            br#"data: {"error":{"message":"dead"},"error":{"message":"dead"}}"#.to_vec(),
        ),
        (
            "invalid utf-8 beside the error",
            b"data: {\"content\":\"x\xff\",\"error\":{\"message\":\"dead\",\"code\":503}}".to_vec(),
        ),
        (
            "unpaired surrogate escape beside the error",
            br#"data: {"error":{"message":"dead"},"delta":"\ud83d"}"#.to_vec(),
        ),
        (
            "error key spelled with different casing",
            br#"data: {"error":{"Message":"dead","Code":503}}"#.to_vec(),
        ),
    ];
    for (name, line) in frames {
        let (code, message) = detect_inband_error(&line)
            .unwrap_or_else(|| panic!("{name}: the frame carries an error"));
        assert!((400..600).contains(&code), "{name}: code {code}");
        assert!(message.contains("dead"), "{name}: {message:?}");
    }
}

#[test]
fn is_event_error_line_cases() {
    // go: internal/proxy/sse_inband_test.go::TestIsEventErrorLine
    for (name, line, want) in [
        ("error label matches", "event: error", true),
        (
            "error label with spacing matches",
            "  event:   error  ",
            true,
        ),
        ("other labels do not match", "event: message", false),
        ("data lines do not match", STEALTH_ERROR_LINE, false),
        ("comments do not match", ": keep-alive", false),
    ] {
        assert_eq!(is_event_error_line(line.as_bytes()), want, "{name}");
    }
}

#[test]
fn sse_copy_inband_error_only_stream_fails() {
    // go: internal/proxy/sse_inband_test.go::TestSSECopy_InbandErrorOnlyStreamFails
    let claude_error = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    for (name, stream) in [
        (
            "error chunk then upstream closes without DONE",
            format!("{STEALTH_ERROR_LINE}\n\n"),
        ),
        (
            "error chunk then DONE sentinel",
            format!("{STEALTH_ERROR_LINE}\n\ndata: [DONE]\n\n"),
        ),
        ("Claude error event then close", claude_error.to_owned()),
    ] {
        let (out, result) = copy(whole(&stream));
        let Err(SseCopyError::Upstream(Error::Upstream { status, .. })) = result else {
            panic!("{name}: expected the in-band provider error to be reported, got {result:?}");
        };
        assert_eq!(
            status, 502,
            "{name}: StatusCode must be 502 so the router fails over"
        );
        // The raw provider chunk is gone: its identifying fields never reach the client.
        assert!(
            !out.contains("Stealth") && !out.contains("provider_unavailable"),
            "{name}: {out:?}"
        );
        let (_, code) = error_frame(&out)
            .unwrap_or_else(|| panic!("{name}: no gateway error frame in {out:?}"));
        assert_eq!(code, "upstream_error", "{name}");
        assert!(
            !out.contains("network_error") && !out.contains("finish_reason"),
            "{name}: {out:?}"
        );
        assert!(out.ends_with(SSE_DONE_FRAME), "{name}: {out:?}");
    }
}

#[test]
fn sse_copy_completed_turn_ignores_trailing_inband_error() {
    // go: internal/proxy/sse_inband_test.go::TestSSECopy_CompletedTurnIgnoresTrailingInbandError
    // The error beside real output is not a failure (codex stream rule).
    let stream = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"forty-two\"}}}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n{STEALTH_ERROR_LINE}\n\ndata: [DONE]\n\n"
    );
    let (out, result) = copy(whole(&stream));
    result.expect("a completed turn with a trailing provider error stays successful");
    assert!(
        out.contains("forty-two"),
        "completed content must survive: {out:?}"
    );
}

#[test]
fn sse_copy_healthy_stream_unaffected_by_inband_detection() {
    // go: internal/proxy/sse_inband_test.go::TestSSECopy_HealthyStreamUnaffectedByInbandDetection
    let stream = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (out, result) = copy(whole(stream));
    result.expect("a healthy stream stays successful");
    assert!(out.contains("\"content\":\"hi\""), "{out:?}");
    assert!(
        error_frame(&out).is_none(),
        "healthy stream gained an error frame: {out:?}"
    );
}

const BILLING_QUOTA_LINE: &str = r#"data: {"id":"gen-sick","object":"chat.completion.chunk","created":1,"model":"sick-model","choices":[],"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#;

#[test]
fn sse_copy_pre_output_billing_quota_is_swallowed_and_reversible() {
    // go: internal/proxy/sse_inband_quota_test.go::TestSSECopy_PreOutputBillingQuotaIsSwallowedAndReversible
    for (name, stream) in [
        (
            "error frame then upstream closes",
            format!("{BILLING_QUOTA_LINE}\n\n"),
        ),
        (
            "error frame then DONE sentinel",
            format!("{BILLING_QUOTA_LINE}\n\ndata: [DONE]\n\n"),
        ),
    ] {
        let (out, result) = copy(whole(&stream));
        let Err(SseCopyError::PreOutputQuota { code, .. }) = result else {
            panic!("{name}: want a PreOutputQuota error, got {result:?}");
        };
        assert_eq!(code, "insufficient_quota", "{name}");
        assert!(
            out.trim().is_empty(),
            "{name}: billing-quota frame reached the client: {out:?}"
        );
        assert!(
            error_frame(&out).is_none(),
            "{name}: a gateway frame stood in: {out:?}"
        );
        assert!(
            !out.contains("exceeded your current quota") && !out.contains("insufficient_quota"),
            "{name}: provider text reached the client: {out:?}"
        );
    }
}

#[test]
fn sse_copy_committed_billing_quota_relays_and_stops_chain() {
    // go: internal/proxy/sse_inband_quota_test.go::TestSSECopy_CommittedBillingQuotaRelaysAndStopsChain
    let stream = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"half an answer\"}}}}]}}\n\n{BILLING_QUOTA_LINE}\n\ndata: [DONE]\n\n"
    );
    let (out, result) = copy(whole(&stream));
    assert!(
        matches!(result, Err(SseCopyError::InbandFinish { .. })),
        "want the in-band stop (chain stops), got {result:?}"
    );
    assert!(
        out.contains("half an answer"),
        "committed output was dropped: {out:?}"
    );
    let (message, _) = error_frame(&out)
        .unwrap_or_else(|| panic!("mid-stream quota error frame not relayed: {out:?}"));
    assert!(
        message.contains("exceeded your current quota"),
        "relayed frame lost the provider reason: {message:?}"
    );
    assert!(
        !out.contains("insufficient_quota"),
        "raw provider frame must stay swallowed: {out:?}"
    );
}

#[test]
fn inband_billing_quota_code_cases() {
    // go: internal/proxy/sse_inband_quota_test.go::TestInbandBillingQuotaCode
    for (name, line, want) in [
        (
            "structured code",
            r#"data: {"choices":[],"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#,
            Some("insufficient_quota"),
        ),
        (
            "structured type",
            r#"data: {"type":"error","error":{"type":"credit_balance_exhausted","message":"credito esaurito"}}"#,
            Some("credit_balance_exhausted"),
        ),
        (
            "autoclaw points code",
            r#"data: {"choices":[],"error":{"code":"insufficient_points","message":"Insufficient points"}}"#,
            Some("insufficient_points"),
        ),
        (
            "numeric code is a rate window, not a budget",
            r#"data: {"error":{"code":429,"message":"rate limited"}}"#,
            None,
        ),
        (
            "code quoted only in prose is not structured",
            r#"data: {"error":{"code":502,"message":"insufficient_quota: exceeded your current quota"}}"#,
            None,
        ),
        (
            "plain content frame",
            r#"data: {"choices":[{"delta":{"content":"hi"}}]}"#,
            None,
        ),
        ("done sentinel", "data: [DONE]", None),
    ] {
        assert_eq!(inband_billing_quota_code(line.as_bytes()), want, "{name}");
    }
}

#[test]
fn detect_inband_sse_error_responses_nested_error() {
    // go: internal/proxy/sse_inband_responses_test.go::TestDetectInbandSSEError_ResponsesNestedError
    // A failed Responses envelope must not read as an answer.
    for (name, payload, want, want_message) in [
        (
            "response.failed with nested error",
            r#"{"type":"response.failed","response":{"error":{"type":"server_is_overloaded","message":"service temporarily overloaded"}}}"#,
            true,
            "service temporarily overloaded",
        ),
        (
            "response.failed model_at_capacity",
            r#"{"type":"response.failed","response":{"error":{"type":"model_at_capacity","message":"capacity"}}}"#,
            true,
            "capacity",
        ),
        (
            "response.completed carries no error",
            r#"{"type":"response.completed","response":{"id":"resp_1"}}"#,
            false,
            "",
        ),
        (
            "null response is not a failure",
            r#"{"type":"response.created","response":null}"#,
            false,
            "",
        ),
        (
            "top-level error still detected",
            r#"{"error":{"type":"overloaded_error","message":"busy"}}"#,
            true,
            "busy",
        ),
        (
            "ordinary content is not a failure",
            r#"{"type":"response.output_text.delta","delta":"hello"}"#,
            false,
            "",
        ),
    ] {
        let found = detect_inband_error(format!("data: {payload}").as_bytes());
        assert_eq!(found.is_some(), want, "{name}: {found:?}");
        if let Some((_, message)) = found {
            assert!(message.contains(want_message), "{name}: {message:?}");
        }
    }
}
