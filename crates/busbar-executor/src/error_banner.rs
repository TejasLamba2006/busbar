//! Upstream fault banners reported as ordinary assistant text on HTTP 200 (Antigravity's
//! "Agent execution terminated due to error ..."). Port of `internal/proxy/error_banner.go`.
//!
//! The bar is deliberately narrow: the WHOLE accumulated text must be banner-shaped, and
//! each pattern is anchored at both ends, so a real answer that merely starts with a fault
//! phrase never classifies as a banner. A banner split across frames is held open while the
//! text is still a prefix of a known lead-in.

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// "Short": a fault banner is a sentence or two; an answer is longer.
const MAX_CHARS: usize = 2000;

/// What a banner may continue with after its opening phrase (status code, short reason,
/// punctuation, model id, retry hint) without introducing a new sentence.
const BANNER_TAIL: &str = r"(?:\s*[:;,(\-]\s*|\s+)?[^.!?;]*$";

static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let tailed = |head: &str| format!("(?i)^{head}{BANNER_TAIL}");
    let anchored = |head: &str| format!("(?i)^{head}$");
    [
        tailed(r"agent\s+(execution\s+)?terminated\s+due\s+to\s+error"),
        anchored(r"agent\s+(execution\s+)?terminated"),
        tailed(r"(request\s+)?(failed|refused)\s*(due\s+to|because|:)"),
        tailed(r"(authentication|authorization|permission)\s+(failed|denied|required)"),
        tailed(r"(quota|rate\s*limit|capacity)\s+(exceeded|exhausted|reached|limit)"),
        tailed(r"(policy|content\s+policy|safety)\s+(violation|blocked|denied)"),
        tailed(r"(502|503|504|429)\b"),
        tailed(r"(service|upstream|gateway)\s+(unavailable|error|failed)"),
        anchored(r"(internal\s+)?server\s+error"),
        anchored(r"(bad\s+gateway|gateway\s+timeout)"),
        tailed(r"(an?\s+)?(unexpected\s+)?error\s+occurred"),
        anchored(
            r"(?:(?:the|this)\s+)?(?:model|claude(?:\s+[a-z0-9.\-]+)*|gemini(?:\s+[a-z0-9.\-]+)*|gpt(?:\s+[a-z0-9.\-]+)*)\s+is\s+no\s+longer\s+available(?:\.\s*please\s+switch\s+to\s+[^!\r\n]+)?",
        ),
        tailed(r"(this\s+)?model\s+(has\s+been\s+)?(deprecated|retired|discontinued)"),
        tailed(r"(the\s+)?(model|upstream)\s+(is\s+)?(currently\s+)?(overloaded|unavailable)"),
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).expect("valid error banner pattern"))
    .collect()
});

/// Prefixes a split banner may arrive in: a frame whose text is a prefix of one is held
/// open, since the next frame may complete the banner.
const LEAD_INS: &[&str] = &[
    "agent",
    "agent execution",
    "agent execution terminated",
    "agent execution terminated due to error",
    "request failed",
    "request refused",
    "error",
    "error occurred",
    "an error occurred",
    "an unexpected error",
    "unexpected error",
    "authentication failed",
    "authentication required",
    "authorization failed",
    "authorization required",
    "permission denied",
    "permission required",
    "quota exceeded",
    "rate limit",
    "rate limit exceeded",
    "capacity exceeded",
    "capacity exhausted",
    "capacity reached",
    "policy violation",
    "content policy",
    "safety blocked",
    "safety denied",
    "safety violation",
    "service unavailable",
    "upstream unavailable",
    "upstream error",
    "upstream failed",
    "gateway timeout",
    "gateway error",
    "gateway failed",
    "bad gateway",
    "internal server error",
    "model is no longer available",
    "model deprecated",
    "model retired",
    "model discontinued",
    "model has been",
    "this model has been",
    "server error",
];

/// Collapses whitespace so a banner split across frames still matches, and bounds the
/// length so a long text is cheap to reject.
fn normalized(text: &str) -> String {
    let text = text.trim();
    let bound = MAX_CHARS * 2;
    let text = if text.len() > bound {
        // Cut on a char boundary at or below the bound.
        let mut end = bound;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    } else {
        text
    };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether the whole text is an upstream fault banner rather than an answer. Empty text
/// is not a banner: callers handle "no content at all" separately.
pub(crate) fn is_error_banner_text(text: &str) -> bool {
    let text = normalized(text);
    !text.is_empty()
        && text.len() <= MAX_CHARS
        && PATTERNS.iter().any(|pattern| pattern.is_match(&text))
}

/// Whether the first letter of the text (past whitespace and an opening quote/bracket) can
/// begin a banner shape or lead-in; a real answer almost never does.
fn starts_with_banner_letter(text: &str) -> bool {
    for byte in text.bytes() {
        if matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'[' | b'{') {
            continue;
        }
        return matches!(
            byte | 0x20,
            b'a' | b'b'
                | b'c'
                | b'd'
                | b'e'
                | b'f'
                | b'g'
                | b'i'
                | b'm'
                | b'p'
                | b'q'
                | b'r'
                | b's'
                | b't'
                | b'u'
        ) || matches!(byte, b'3'..=b'5');
    }
    false
}

/// Whether text might still turn out to be a banner and the stream must not be committed
/// yet: it already matches one, or is a strict prefix of a lead-in ("Agent execution").
pub(crate) fn is_banner_suspect(text: &str) -> bool {
    if !starts_with_banner_letter(text) {
        return false;
    }
    let text = normalized(text);
    if text.is_empty() {
        return false;
    }
    if is_error_banner_text(&text) {
        return true;
    }
    let lower = text.to_lowercase();
    LEAD_INS.iter().any(|lead| lead.starts_with(&lower))
}

/// The assistant text carried by a chunk of SSE bytes: an OpenAI delta's `content` (string
/// or text parts), a Claude `content_block_delta`'s `text`, a Responses `delta`/`text`.
/// Non-data lines (comments, `[DONE]`) contribute nothing.
pub(crate) fn extract_sse_text(chunk: &[u8]) -> String {
    let mut out = String::new();
    let mut saw_data_line = false;
    for line in chunk.split(|byte| *byte == b'\n') {
        let trimmed = line.trim_ascii();
        let Some(payload) = trimmed.strip_prefix(b"data:") else {
            continue;
        };
        saw_data_line = true;
        let payload = payload.trim_ascii();
        if payload.is_empty() || payload == b"[DONE]" {
            continue;
        }
        append_json_text(&mut out, payload);
    }
    // The event scanner hands over the bare payload without its `data:` line; a raw chunk
    // still carries it. Both shapes reach here, so fall back to one JSON frame.
    if !saw_data_line {
        let trimmed = chunk.trim_ascii();
        if trimmed.first() == Some(&b'{') {
            append_json_text(&mut out, trimmed);
        }
    }
    out
}

fn append_json_text(out: &mut String, payload: &[u8]) {
    let Ok(frame) = serde_json::from_slice::<Value>(payload) else {
        return;
    };
    for choice in frame["choices"].as_array().into_iter().flatten() {
        append_content_text(out, &choice["delta"]["content"]);
        append_content_text(out, &choice["delta"]["reasoning_content"]);
        append_content_text(out, &choice["message"]["content"]);
    }
    append_content_text(out, &frame["content_block"]["text"]);
    // `delta` is a string on the Responses API and an object with `text` on Anthropic.
    match &frame["delta"] {
        Value::String(text) => out.push_str(text),
        Value::Object(delta) => {
            if let Some(text) = delta.get("text") {
                append_content_text(out, text);
            }
        }
        _ => {}
    }
    if let Some(text) = frame["text"].as_str() {
        out.push_str(text);
    }
}

/// A content value that is a string or an array of `{type:"text", text}` parts. Tool-call
/// content contributes nothing: a tool call is an answer even without prose.
fn append_content_text(out: &mut String, content: &Value) {
    match content {
        Value::String(text) => out.push_str(text),
        Value::Array(parts) => {
            for part in parts {
                if part["type"].as_str() == Some("text") {
                    out.push_str(part["text"].as_str().unwrap_or_default());
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    use crate::stream_peeker::StreamContentPeeker;

    // go: internal/proxy/error_banner_test.go::TestIsErrorBannerText
    #[test]
    fn matches_known_banners() {
        for text in [
            "Agent execution terminated due to error: upstream 502",
            "Agent terminated",
            "Request failed: connection reset",
            "Authentication failed for this provider",
            "Quota exceeded for this model",
            "Rate limit reached, try again later",
            "Content policy violation",
            "502 Bad Gateway",
            "Service unavailable",
            "Internal server error",
            "The model is currently overloaded",
            "Claude Sonnet 4.6 is no longer available. Please switch to Claude Sonnet 5.5.",
            "Claude Opus 4.6 is no longer available. Please switch to Claude Opus 5.5.",
            "The model is no longer available",
            "This model has been deprecated",
            "An error occurred while generating the response",
        ] {
            assert!(is_error_banner_text(text), "{text}");
        }
    }

    // go: internal/proxy/error_banner_test.go::TestIsErrorBannerTextRejectsRealAnswers
    #[test]
    fn rejects_real_answers() {
        for text in [
            "",
            "Errors are normal in distributed systems, and here is why.",
            "The timeout you configured is 30 seconds; increase it to 60.",
            "Here is the code that produces the error banner you asked about.",
            "Sure — the quota exceeded path is handled on line 42 of fallback.go.",
            "The old /v1/scratch endpoint is no longer available. Please switch to /v2/scratch.",
            "Legacy auth is no longer available",
            "This API is no longer available.",
            "The feature is no longer available in v1, but you can use v2 by following this guide: https://example.com",
            "Claude",
            "Gemini",
        ] {
            assert!(!is_error_banner_text(text), "{text}");
        }
    }

    // go: internal/proxy/error_banner_test.go::TestIsErrorBannerTextRejectsLongText
    #[test]
    fn rejects_long_text() {
        let long = format!(
            "Agent execution terminated due to error: {}",
            "context ".repeat(400)
        );
        assert!(!is_error_banner_text(&long));
    }

    // go: internal/proxy/error_banner_test.go::TestIsBannerSuspectHoldsPrefixes
    #[test]
    fn suspect_holds_prefixes_and_commits_answers() {
        for prefix in ["Agent", "Agent execution", "Request fai", "Quota", "502"] {
            assert!(is_banner_suspect(prefix), "{prefix}");
        }
        for text in ["Here", "The", "Sure", "Errors are"] {
            assert!(!is_banner_suspect(text), "{text}");
        }
    }

    // go: internal/proxy/error_banner_lead_ins_test.go::TestIsBannerSuspectHoldsUncoveredBannerOpenings
    #[test]
    fn suspect_holds_uncovered_banner_openings() {
        for prefix in [
            "Request refused",
            "capacity exceeded",
            "capacity exhausted",
            "authentication required",
            "authorization required",
            "safety denied",
            "gateway error",
            "model deprecated",
            "model retired",
        ] {
            assert!(is_banner_suspect(prefix), "{prefix}");
        }
    }

    // go: internal/proxy/error_banner_test.go::TestExtractSSEText
    #[test]
    fn extracts_text_from_every_wire() {
        for (chunk, want) in [
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
                "hello",
            ),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}]}\n\n",
                "hi",
            ),
            (
                "data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"claude\"}}\n\n",
                "claude",
            ),
            (
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"resp\"}\n\n",
                "resp",
            ),
            ("data: [DONE]\n\n: keep-alive\n\n", ""),
        ] {
            assert_eq!(extract_sse_text(chunk.as_bytes()), want, "{chunk}");
        }
    }

    /// Drives the peeker the way the stream adapter does and returns what was committed.
    fn run(frames: &[&str]) -> (String, Result<(), &'static str>) {
        let mut peeker = StreamContentPeeker::new();
        let mut out = Vec::new();
        for frame in frames {
            if let Some(bytes) = peeker.push(Bytes::from(frame.to_string())) {
                out.extend_from_slice(&bytes);
            }
        }
        let result = peeker.finish().map(|rest| {
            if let Some(bytes) = rest {
                out.extend_from_slice(&bytes);
            }
        });
        (String::from_utf8(out).unwrap(), result)
    }

    // go: internal/proxy/error_banner_test.go::TestStreamContentPeekerFailsBannerOnlyTurn
    #[test]
    fn peeker_fails_banner_only_turn() {
        let (out, result) = run(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"Agent execution \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"terminated due to error\"}}]}\n\n",
            "data: [DONE]\n\n",
        ]);
        assert!(result.is_err());
        assert!(
            out.is_empty(),
            "nothing may be committed for a banner turn: {out:?}"
        );
    }

    // go: internal/proxy/error_banner_test.go::TestStreamContentPeekerCommitsRealAnswer
    #[test]
    fn peeker_commits_real_answer() {
        let frame = "data: {\"choices\":[{\"delta\":{\"content\":\"Here is the fix: read the error.\"}}]}\n\n";
        let (out, result) = run(&[frame]);
        assert!(result.is_ok());
        assert_eq!(out, frame);
    }

    // go: internal/proxy/error_banner_test.go::TestPeekerRelaysThinkingStream
    #[test]
    fn peeker_relays_thinking_stream() {
        let (out, result) = run(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"role\":\"assistant\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"step one\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
        ]);
        assert!(result.is_ok());
        assert!(out.contains("step one") && out.contains("done"), "{out}");
    }

    const SPLIT_BANNER: &str = "data: {\"id\":\"chatcmpl-0123456789abcdef\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"gemini-3-pro\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Agent execution terminated due to error: upstream 502\"},\"finish_reason\":null}]}\n\n";

    // go: internal/proxy/error_banner_test.go::TestPeekerHoldsSplitBeforeContentField
    #[test]
    fn peeker_holds_split_before_content_field() {
        let (first, second) = SPLIT_BANNER.split_at(60);
        assert!(SPLIT_BANNER.len() > 60);
        assert!(!first.ends_with("\n\n"), "split must land inside the SSE frame");
        let mut peeker = StreamContentPeeker::new();
        assert!(peeker.push(Bytes::from(first.to_owned())).is_none());
        assert!(peeker.push(Bytes::from(second.to_owned())).is_none());
        assert!(peeker.finish().is_err());
    }

    // go: internal/proxy/error_banner_test.go::TestPeekerRelaysSplitRealAnswer
    #[test]
    fn peeker_relays_split_real_answer() {
        let frame = "data: {\"id\":\"chatcmpl-0123456789abcdef\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"gemini-3-pro\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Here is a real answer that runs long enough to outgrow any banner shape.\"},\"finish_reason\":null}]}\n\n";
        let (first, second) = frame.split_at(60);
        let (out, result) = run(&[first, second]);
        assert!(result.is_ok());
        assert_eq!(out, frame);
    }

    // go: internal/proxy/error_banner_lead_ins_test.go::TestStreamContentPeekerFailsSplitRequestRefusedBanner
    #[test]
    fn peeker_fails_split_request_refused_banner() {
        let (out, result) = run(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"Request refused\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\": quota exhausted\"}}]}\n\n",
            "data: [DONE]\n\n",
        ]);
        assert!(result.is_err());
        assert!(out.is_empty(), "{out:?}");
    }
}
