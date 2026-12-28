//! Reads a model-test probe's response into the dashboard verdict (Go `model_test_ping.go`,
//! `model_test_body.go`, `model_test_verdict.go`): a 200 is not a pass, so the verdict comes out of
//! the payload the kind's endpoint answered with.

use serde_json::{Map, Value, json};

/// Longest detail a failed probe shows, so a proxied HTML error page cannot fill a dashboard row.
pub(super) const PROBE_TEXT_LIMIT: usize = 240;

/// The dashboard verdict: `{ok, latencyMs, status, note, error, blocked, resetAt}`.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct ProbeResult {
    pub ok: bool,
    pub status: u16,
    pub note: String,
    pub error: String,
    pub blocked: bool,
    pub reset_at: String,
}

impl ProbeResult {
    fn failed(status: u16, error: impl Into<String>) -> Self {
        Self {
            status,
            error: error.into(),
            ..Self::default()
        }
    }

    fn passed(status: u16, note: &str) -> Self {
        Self {
            ok: true,
            status,
            note: note.to_owned(),
            ..Self::default()
        }
    }

    /// The JSON the dashboard reads; zero-valued fields are omitted like Go's `omitempty`.
    pub(super) fn to_json(&self, latency_ms: u128) -> Value {
        let mut out = json!({"ok":self.ok,"latencyMs":latency_ms});
        if self.status != 0 {
            out["status"] = json!(self.status);
        }
        if !self.note.is_empty() {
            out["note"] = json!(self.note);
        }
        if !self.error.is_empty() {
            out["error"] = json!(self.error);
        }
        if self.blocked {
            out["blocked"] = json!(true);
        }
        if !self.reset_at.is_empty() {
            out["resetAt"] = json!(self.reset_at);
        }
        out
    }
}

/// Whether the dashboard asked for something the probe knows how to run. `""` and `"llm"` are the
/// chat lane; an unrecognised kind is refused.
pub(super) fn is_probe_kind(kind: &str) -> bool {
    matches!(
        kind,
        "" | "llm" | "embedding" | "image" | "tts" | "stt" | "video" | "systemone"
    )
}

/// A probe response decoded per kind on demand.
struct ProbeBody<'a> {
    raw: &'a [u8],
    object: Option<Map<String, Value>>,
}

impl<'a> ProbeBody<'a> {
    fn parse(raw: &'a [u8]) -> Self {
        // Cline and Clinepass wrap a non-streaming reply in {"success":true,"data":…}; without
        // unwrapping, a working provider reads as an empty completion.
        let raw = busbar_translator::shared::response_content::unwrap_cline_envelope(raw);
        let object = match serde_json::from_slice(raw) {
            Ok(Value::Object(object)) => Some(object),
            _ => None,
        };
        Self { raw, object }
    }

    fn field(&self, key: &str) -> Option<&Value> {
        self.object.as_ref()?.get(key)
    }

    fn field_string(&self, key: &str) -> &str {
        self.field(key).and_then(Value::as_str).unwrap_or_default()
    }

    fn array(&self, key: &str) -> Option<&Vec<Value>> {
        self.field(key)?.as_array()
    }

    fn has_embedding(&self) -> bool {
        self.array("data")
            .and_then(|items| items.first())
            .and_then(|item| item.get("embedding"))
            .and_then(Value::as_array)
            .is_some_and(|vector| !vector.is_empty())
    }

    fn has_images(&self) -> bool {
        self.array("data")
            .and_then(|items| items.first())
            .is_some_and(|first| {
                first
                    .get("url")
                    .and_then(Value::as_str)
                    .is_some_and(|url| !url.is_empty())
                    || first.get("b64_json").is_some()
            })
    }

    /// A video job endpoint answers with the job it created: an id, a status, or a URL.
    fn has_video_job(&self) -> bool {
        self.has_images()
            || ["id", "video_url", "url", "status"]
                .iter()
                .any(|key| !self.field_string(key).is_empty())
    }

    /// Both speech shapes: the binary recording streamed straight through, and the
    /// `{"audio":"base64"}` envelope.
    fn has_audio(&self) -> bool {
        if self.object.is_none() {
            return !self.raw.trim_ascii().is_empty();
        }
        !self.field_string("audio").is_empty()
    }

    fn has_text(&self) -> bool {
        !self.field_string("text").trim().is_empty()
    }

    fn has_answers(&self) -> bool {
        ["answers", "fields", "values", "result"]
            .iter()
            .filter_map(|key| self.field(key))
            .any(|value| match value {
                Value::Null => false,
                Value::Object(object) => !object.is_empty(),
                _ => true,
            })
    }

    /// An `error` field carried under HTTP 200: a string, or an object carrying a message.
    fn error_message(&self) -> Option<String> {
        let raw = self.field("error").filter(|value| !value.is_null())?;
        if let Some(message) = raw.as_str().filter(|message| !message.is_empty()) {
            return Some(message.to_owned());
        }
        if let Some(message) = raw
            .get("message")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
        {
            return Some(message.to_owned());
        }
        Some(raw.to_string())
    }

    /// A provider that answered 200 carrying a status of its own that is not success.
    fn provider_status_error(&self) -> Option<(&str, &str)> {
        let status = self.field_string("status");
        if matches!(status, "" | "200" | "0") {
            return None;
        }
        ["msg", "message"]
            .iter()
            .map(|key| self.field_string(key))
            .find(|message| !message.is_empty())
            .map(|message| (status, message))
    }

    fn first_choice(&self) -> Option<Choice> {
        let first = self.array("choices")?.first()?.as_object()?;
        let message = first.get("message").and_then(Value::as_object);
        let from_message = |key: &str| message.and_then(|message| message.get(key));
        let content = match from_message("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(blocks)) => blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect(),
            _ => String::new(),
        };
        let reasoning = ["reasoning", "reasoning_content", "thinking", "thinking_content"]
            .iter()
            .filter_map(|key| from_message(key).and_then(Value::as_str))
            .find(|text| !text.is_empty())
            .unwrap_or_default()
            .to_owned();
        Some(Choice {
            finish_reason: first
                .get("finish_reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            content,
            reasoning,
            has_tool_calls: from_message("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|calls| !calls.is_empty()),
        })
    }
}

struct Choice {
    finish_reason: String,
    content: String,
    reasoning: String,
    has_tool_calls: bool,
}

impl Choice {
    /// A message that spent its whole budget thinking and said nothing: a truncated answer on a
    /// working connection, not an empty one.
    fn reasoning_only(&self) -> bool {
        !self.reasoning.is_empty() && self.content.trim().is_empty() && !self.has_tool_calls
    }
}

/// The most specific message out of an error payload: the gateway's `{"error":{"message":…}}`
/// envelope first, then the flatter shapes a provider produces, the raw body last (HTML collapsed).
fn probe_error_text(raw: &[u8], parsed: &ProbeBody) -> String {
    if let Some(message) = parsed.error_message() {
        return message;
    }
    for key in ["msg", "message", "detail"] {
        let message = parsed.field_string(key);
        if !message.is_empty() {
            return message.to_owned();
        }
    }
    sanitize_html_body(String::from_utf8_lossy(raw).trim())
}

/// An HTML error page collapsed to a short human-readable string; other bodies pass unchanged.
fn sanitize_html_body(text: &str) -> String {
    let lower = text.trim().to_lowercase();
    if !(lower.starts_with("<!doctype html") || lower.starts_with("<html")) {
        return text.to_owned();
    }
    if lower.contains("cloudflare") && lower.contains("attention required") {
        return "Cloudflare WAF challenge (Attention Required!)".into();
    }
    if let Some(title) = extract_title(text) {
        return title;
    }
    static TAG: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"<[^>]*>").expect("tag regex"));
    TAG.replace_all(text, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The trimmed text of the first `<title>`, case-insensitive.
fn extract_title(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let start = lower.find("<title>")? + "<title>".len();
    let end = start + lower.get(start..)?.find("</title>")?;
    let title = text.get(start..end)?.trim();
    (!title.is_empty()).then(|| title.to_owned())
}

/// The `": <detail>"` tail of an HTTP failure.
fn probe_detail(detail: &str) -> String {
    let detail = truncate_detail(detail, PROBE_TEXT_LIMIT);
    if detail.is_empty() {
        String::new()
    } else {
        format!(": {detail}")
    }
}

fn truncate_detail(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Gateway-authored sentences meaning "this account is parked, nothing was asked of the model"
/// (Go `cooldownMarkers`); a provider's own quota wording never matches.
const COOLDOWN_MARKERS: [&str; 2] = [
    "(all in cooldown, earliest reset ",
    "all connections for this provider are rate-limited",
];

/// `Some(resetAt)` (possibly empty) when `error_text` is a gateway cooldown refusal, whatever the
/// status the lane wrapped it in.
pub(super) fn cooldown_verdict(error_text: &str) -> Option<String> {
    COOLDOWN_MARKERS
        .iter()
        .any(|marker| error_text.contains(marker))
        .then(|| extract_earliest_reset(error_text))
}

/// The RFC 3339 stamp of the selector's cooldown sentence, or `""` when the text carries none or a
/// half-written one: the parse is the validation.
pub(super) fn extract_earliest_reset(error_text: &str) -> String {
    let Some((_, rest)) = error_text.split_once("earliest reset ") else {
        return String::new();
    };
    rest.split_whitespace()
        .find_map(|field| {
            let candidate = field.trim_matches([')', ';', ',', '\r', '\n', '\t']);
            chrono::DateTime::parse_from_rfc3339(candidate)
                .ok()
                .map(|_| candidate.to_owned())
        })
        .unwrap_or_default()
}

/// Whether an SSE body carries a chunk with at least one choice.
fn has_received_first_token(body: &[u8]) -> bool {
    String::from_utf8_lossy(body).lines().any(|line| {
        let Some(payload) = line.trim().strip_prefix("data:") else {
            return false;
        };
        let payload = payload.trim();
        !payload.is_empty()
            && payload != "[DONE]"
            && serde_json::from_str::<Value>(payload).is_ok_and(|chunk| {
                chunk
                    .get("choices")
                    .and_then(Value::as_array)
                    .is_some_and(|choices| !choices.is_empty())
            })
    })
}

/// Decides pass or fail from the probe response of `kind`.
pub(super) fn read_probe_result(kind: &str, status: u16, body: &[u8]) -> ProbeResult {
    let parsed = ProbeBody::parse(body);
    // A mid-stream timeout or abort: a first token already seen is a pass with a caveat, nothing
    // at all is inconclusive.
    if matches!(status, 499 | 504) && has_received_first_token(body) {
        return ProbeResult::passed(status, "inconclusive (first token received)");
    }
    if matches!(status, 499 | 504) && body.trim_ascii().is_empty() {
        return ProbeResult::failed(status, "");
    }
    if status != 200 {
        let error_text = probe_error_text(body, &parsed);
        let mut result = ProbeResult::failed(
            status,
            format!("HTTP {status}{}", probe_detail(&error_text)),
        );
        if let Some(reset_at) = cooldown_verdict(&error_text) {
            result.blocked = true;
            result.reset_at = reset_at;
        }
        return result;
    }
    verdict_for_kind(kind, &parsed, status)
}

/// Whether this endpoint returned the thing it is for.
fn verdict_for_kind(kind: &str, parsed: &ProbeBody, status: u16) -> ProbeResult {
    let missing = match kind {
        "embedding" if !parsed.has_embedding() => "Provider returned no embedding data",
        "image" if !parsed.has_images() => "Provider returned no image data for this model",
        "video" if !parsed.has_video_job() => "Provider returned no video job for this model",
        "tts" if !parsed.has_audio() => "Provider returned no audio for this model",
        "stt" if !parsed.has_text() => "Provider returned no transcription text for this model",
        "systemone" if !parsed.has_answers() => "Provider returned no answers for this model",
        "embedding" | "image" | "video" | "tts" | "stt" | "systemone" => {
            return ProbeResult::passed(status, "");
        }
        _ => return chat_verdict(parsed, status),
    };
    ProbeResult::failed(status, missing)
}

/// The Chat Completions shape. In order: an error envelope under HTTP 200, a provider-reported
/// status that is not success, then no completion at all. A length-limited reasoning reply is a
/// pass: that model spent its budget thinking, which is a working connection.
fn chat_verdict(parsed: &ProbeBody, status: u16) -> ProbeResult {
    if let Some(message) = parsed.error_message() {
        return ProbeResult::failed(status, truncate_detail(&message, PROBE_TEXT_LIMIT));
    }
    if let Some((provider_status, text)) = parsed.provider_status_error() {
        return ProbeResult::failed(
            status,
            format!(
                "Provider status {provider_status}: {}",
                truncate_detail(text, PROBE_TEXT_LIMIT)
            ),
        );
    }
    let Some(choice) = parsed.first_choice() else {
        return ProbeResult::failed(
            status,
            "Provider returned no completion choices for this model",
        );
    };
    if choice.finish_reason == "length" && choice.reasoning_only() {
        return ProbeResult::passed(status, "reasoning-only response (length-limited)");
    }
    ProbeResult::passed(status, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/handlers/media/model_test_ping_cooldown_test.go::TestReadProbeResult_CooldownVerdict
    #[test]
    fn read_probe_result_cooldown_verdict() {
        const STAMP: &str = "2026-10-09T03:00:00Z";
        let chat = |message: &str| {
            format!(r#"{{"error":{{"message":"{message}","type":"server_error","code":"bad_gateway"}}}}"#)
        };
        let media = |message: &str| {
            format!(r#"{{"error":{{"message":"{message}","type":"invalid_request_error","code":"404"}}}}"#)
        };
        let long = "p".repeat(240);
        // (name, status, body, wantBlock, wantReset)
        let cases = [
            (
                "chat lane wraps the selector error in a 502",
                502,
                chat(&format!("upstream error: no available connections for provider: deepseek (all in cooldown, earliest reset {STAMP})")),
                true,
                STAMP,
            ),
            (
                "media lane reports the same selector error as a 404",
                404,
                media(&format!("no available connections for provider: deepseek (all in cooldown, earliest reset {STAMP})")),
                true,
                STAMP,
            ),
            (
                "combo lane 429 when every entry came back retryable",
                429,
                media("all connections for this provider are rate-limited"),
                true,
                "",
            ),
            (
                "truncated probe body yields no stamp rather than a partial one",
                502,
                chat(&format!("upstream error: no available connections for provider: {long} (all in cooldown, earliest reset 2026-10-09T03:00)")),
                true,
                "",
            ),
            (
                "model-scoped quota 429 is a failure, not a cooldown",
                429,
                media("Rate limit reached for deepseek-chat on this account"),
                false,
                "",
            ),
            (
                "an upstream message mentioning cooldown is not a gateway park",
                429,
                media("account is in cooldown at the provider, retry later"),
                false,
                "",
            ),
            (
                "all accounts excluded is a real failure, not a park",
                404,
                media("no available connections for provider: deepseek (all excluded)"),
                false,
                "",
            ),
            (
                "unhealthy provider 502 stays a failure",
                502,
                chat("upstream error: provider deepseek/deepseek-chat is unhealthy"),
                false,
                "",
            ),
        ];
        for (name, status, body, want_block, want_reset) in cases {
            let got = read_probe_result("", status, body.as_bytes());
            assert_eq!(got.blocked, want_block, "{name}: blocked (error {:?})", got.error);
            assert_eq!(got.reset_at, want_reset, "{name}: resetAt");
            assert!(
                !want_block || !got.error.is_empty(),
                "{name}: a blocked verdict must still carry the reason for the dashboard row"
            );
        }
    }

    // go: internal/handlers/media/model_test_ping_cooldown_test.go::TestExtractEarliestReset
    #[test]
    fn extract_earliest_reset_keeps_only_real_timestamps() {
        let cases = [
            ("full sentence", "all in cooldown, earliest reset 2026-10-09T03:00:00Z)", "2026-10-09T03:00:00Z"),
            ("followed by prose", "all in cooldown, earliest reset 2026-10-09T03:00:00Z; retry later", "2026-10-09T03:00:00Z"),
            ("cut mid-value", "all in cooldown, earliest reset 2026-10-09T03:00", ""),
            ("no stamp at all", "all connections for this provider are rate-limited", ""),
            ("non-timestamp payload", "all in cooldown, earliest reset soon", ""),
        ];
        for (name, text, want) in cases {
            assert_eq!(extract_earliest_reset(text), want, "{name}");
        }
    }

    // go: internal/handlers/media/model_test_ping_kind_test.go::TestIsProbeKindAcceptsUpstreamKinds
    #[test]
    fn is_probe_kind_accepts_upstream_kinds() {
        for (kind, want) in [
            ("", true),
            ("llm", true),
            ("embedding", true),
            ("image", true),
            ("tts", true),
            ("stt", true),
            ("video", true),
            ("systemone", true),
            ("bogus", false),
        ] {
            assert_eq!(is_probe_kind(kind), want, "{kind:?}");
        }
    }

    // go: internal/handlers/media/model_test_ping_test.go::TestReadProbeResult_BlockedCooldownResponse
    #[test]
    fn read_probe_result_blocked_cooldown_response() {
        let res = read_probe_result(
            "",
            502,
            br#"{"error":{"message":"no available connections for provider: deepseek (all in cooldown, earliest reset 2026-10-09T01:00:00Z)","code":502}}"#,
        );
        assert!(!res.ok, "expected OK to be false for 502");
        assert!(res.blocked, "expected Blocked to be true for all in cooldown");
        assert_eq!(res.reset_at, "2026-10-09T01:00:00Z");
    }

    // go: internal/handlers/media/model_test_ping_test.go::TestReadProbeResult_StandardErrorIsNotBlocked
    #[test]
    fn read_probe_result_standard_error_is_not_blocked() {
        let res = read_probe_result("", 500, br#"{"error":{"message":"upstream error: internal failure"}}"#);
        assert!(!res.ok);
        assert!(!res.blocked, "standard 500 error is not blocked");
        assert_eq!(res.reset_at, "");
    }

    // go: internal/handlers/media/model_test_ping_test.go::TestReadProbeResult_MidStreamTimeoutInconclusive
    #[test]
    fn read_probe_result_mid_stream_timeout_is_inconclusive() {
        let first = read_probe_result("", 499, br#"data: {"choices":[{"delta":{"content":"hello"}}]} "#);
        assert!(first.ok, "stream with first token: error {:?}", first.error);
        assert_eq!(first.note, "inconclusive (first token received)");

        let empty = read_probe_result("", 499, b"");
        assert!(!empty.ok, "empty aborted probe");
        assert_eq!(empty.error, "", "inconclusive probe carries no error text");
    }

    // go: internal/handlers/media/model_test_ping_test.go::TestReadProbeResult_ReviewerFindingsAndRequirements
    #[test]
    fn read_probe_result_reviewer_findings_and_requirements() {
        // 200 error envelope containing metadata-colon foo returns ok false with the real error
        let res = read_probe_result("", 200, br#"{"error":{"message":"invalid metadata-colon foo"}}"#);
        assert!(!res.ok, "200 error envelope");
        assert!(!res.error.is_empty(), "expected non-empty error for 200 error envelope");
        assert_eq!(res.note, "");

        // 200 stream with only DONE returns ok false
        let res = read_probe_result("", 200, b"data: [DONE]");
        assert!(!res.ok, "stream with only [DONE]");
        assert_eq!(res.note, "");

        // 503, 429 and 401 with empty bodies keep the HTTP status in the error
        for code in [503, 429, 401] {
            let res = read_probe_result("", code, b"");
            assert!(!res.ok, "code {code}");
            assert!(res.error.contains("HTTP "), "code {code}: {:?}", res.error);
        }

        // mid-stream timeout stays inconclusive with ok false and empty error
        let res = read_probe_result("", 499, b"");
        assert!(!res.ok);
        assert_eq!(res.error, "");

        // completed healthy 200 stays ok and is never labelled inconclusive
        let res = read_probe_result("", 200, br#"{"choices":[{"message":{"content":"hello"}}]}"#);
        assert!(res.ok, "healthy 200: {:?}", res.error);
        assert_eq!(res.note, "");
    }

    // go: internal/handlers/media/model_test_ping_test.go::TestReadProbeResult_HTMLErrorBodies
    #[test]
    fn read_probe_result_html_error_bodies() {
        // 429 Cloudflare challenge page is summarized
        let res = read_probe_result(
            "",
            429,
            b"<!DOCTYPE html><html><head><title>Attention Required! | Cloudflare</title></head><body>cloudflare WAF block</body></html>",
        );
        assert!(!res.ok);
        assert!(res.error.contains("Cloudflare WAF challenge (Attention Required!)"), "{:?}", res.error);
        assert!(res.error.contains("HTTP 429"), "{:?}", res.error);

        // 502 with title uses the title text
        let res = read_probe_result(
            "",
            502,
            b"<html><head><title>502 Bad Gateway</title></head><body><h1>502 Bad Gateway</h1><p>The server returned an invalid response.</p></body></html>",
        );
        assert!(!res.ok);
        assert!(res.error.contains("502 Bad Gateway"), "{:?}", res.error);
        assert!(!res.error.contains("<h1>") && !res.error.contains("</body>"), "{:?}", res.error);

        // bare HTML without title is stripped to plain text
        let res = read_probe_result("", 500, b"<!DOCTYPE html><html><body><div>upstream error</div></body></html>");
        assert!(!res.ok);
        assert!(res.error.contains("upstream error"), "{:?}", res.error);
        assert!(!res.error.contains('<') && !res.error.contains('>'), "{:?}", res.error);

        // long HTML title is truncated at the text limit
        let long_title = "x".repeat(300);
        let res = read_probe_result(
            "",
            502,
            format!("<html><head><title>{long_title}</title></head><body></body></html>").as_bytes(),
        );
        assert!(!res.ok);
        assert!(res.error.starts_with("HTTP 502:"), "{:?}", res.error);
        let detail = res.error.strip_prefix("HTTP 502: ").unwrap();
        assert!(detail.ends_with('…'), "{detail:?}");
        assert!(detail.trim_end_matches('…').len() <= PROBE_TEXT_LIMIT, "{} bytes", detail.len());

        // non-HTML error body passes through unchanged
        let res = read_probe_result("", 502, br#"{"error":{"message":"upstream quota exceeded"}}"#);
        assert!(!res.ok);
        assert_eq!(res.error, "HTTP 502: upstream quota exceeded");
    }
}
