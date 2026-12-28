#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::time::Duration;

use axum::body::to_bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use busbar_chat::retry::*;

fn retry_after_body(base: DateTime<Utc>, wait: Duration) -> String {
    let at = base + chrono::Duration::from_std(wait).expect("wait");
    format!(
        r#"{{"error":{{"message":"rate limited","retryAfter":"{}"}}}}"#,
        at.to_rfc3339_opts(SecondsFormat::Nanos, true)
    )
}

fn retry_info_body(delay: &str) -> String {
    format!(
        r#"{{"error":{{"code":429,"message":"Resource has been exhausted","status":"RESOURCE_EXHAUSTED","details":[{{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"{delay}"}}]}}}}"#
    )
}

const RATE_LIMITED_BODY: &str = r#"{"error":{"message":"rate limited"}}"#;

fn near(got: Duration, want: Duration, slack: Duration) -> bool {
    got.abs_diff(want) <= slack
}

// go: internal/handlers/chat/retry_after_body_test.go::TestRetryAfterBodyKeepsTheWaitItAsksFor
#[test]
fn retry_after_body_keeps_the_wait_it_asks_for() {
    let want = Duration::from_secs(1);
    let now = Utc::now();
    let base = now.with_nanosecond_999ms();
    let encoded = retry_after_body(base, want);
    let instant = DateTime::parse_from_rfc3339(&extract_retry_after(encoded.as_bytes()))
        .expect("the router reads the instant");
    let got = (instant.with_timezone(&Utc) - base)
        .to_std()
        .unwrap_or_default();
    assert!(
        got >= want - Duration::from_millis(50),
        "the encoded wait lost its sub-second part: {got:?}"
    );
    let failure = UpstreamFailure::new(429, encoded);
    assert!(retry_after_wait(&failure).is_some_and(|wait| !wait.is_zero()));
}

trait LateInSecond {
    fn with_nanosecond_999ms(self) -> DateTime<Utc>;
}
impl LateInSecond for DateTime<Utc> {
    fn with_nanosecond_999ms(self) -> DateTime<Utc> {
        DateTime::from_timestamp(self.timestamp(), 999_000_000).expect("timestamp")
    }
}

struct NumericCase {
    name: &'static str,
    body: String,
    want: Option<DateTime<Utc>>,
    verbatim: Option<&'static str>,
}

fn numeric_cases() -> Vec<NumericCase> {
    let future =
        DateTime::from_timestamp((Utc::now() + chrono::Duration::seconds(90)).timestamp(), 0)
            .expect("future");
    let iso = future.to_rfc3339_opts(SecondsFormat::Secs, true);
    let epoch_sec = future.timestamp().to_string();
    let epoch_ms = future.timestamp_millis().to_string();
    let in_90 = Utc::now() + chrono::Duration::seconds(90);
    let in_2m = Utc::now() + chrono::Duration::minutes(2);
    let case = |name, body: String, want: Option<DateTime<Utc>>| NumericCase {
        name,
        body,
        want,
        verbatim: None,
    };
    let verbatim = |name, body: String, text| NumericCase {
        name,
        body,
        want: None,
        verbatim: Some(text),
    };
    let empty = |name, body: String| case(name, body, None);
    vec![
        case(
            "resets_at epoch seconds",
            format!(r#"{{"error":{{"resets_at":{epoch_sec}}}}}"#),
            Some(future),
        ),
        case(
            "resets_at epoch milliseconds",
            format!(r#"{{"resets_at":{epoch_ms}}}"#),
            Some(future),
        ),
        case(
            "resets_at numeric string seconds",
            format!(r#"{{"error":{{"resets_at":"{epoch_sec}"}}}}"#),
            Some(future),
        ),
        case(
            "resets_at numeric string milliseconds",
            format!(r#"{{"resetsAt":"{epoch_ms}"}}"#),
            Some(future),
        ),
        case(
            "resets_at ISO string",
            format!(r#"{{"error":{{"resets_at":"{iso}"}}}}"#),
            Some(future),
        ),
        case(
            "resetsAt ISO string top level",
            format!(r#"{{"resetsAt":"{iso}"}}"#),
            Some(future),
        ),
        case(
            "top level resets_at wins over a nested one",
            format!(
                r#"{{"resets_at":{epoch_sec},"error":{{"resets_at":{}}}}}"#,
                future.timestamp() + 3600
            ),
            Some(future),
        ),
        case(
            "retry_after_ms number",
            r#"{"retry_after_ms":90000}"#.into(),
            Some(in_90),
        ),
        case(
            "retryAfterMs numeric string",
            r#"{"error":{"retryAfterMs":"90000"}}"#.into(),
            Some(in_90),
        ),
        case(
            "retry_after numeric seconds",
            r#"{"retry_after":90}"#.into(),
            Some(in_90),
        ),
        case(
            "retryAfter numeric seconds",
            r#"{"retryAfter":90}"#.into(),
            Some(in_90),
        ),
        case(
            "nested retryAfter numeric seconds",
            r#"{"error":{"retryAfter":90}}"#.into(),
            Some(in_90),
        ),
        verbatim(
            "retryAfter numeric string seconds",
            r#"{"error":{"retryAfter":"90"}}"#.into(),
            "90",
        ),
        NumericCase {
            name: "retryAfter ISO string is preserved",
            body: format!(r#"{{"error":{{"message":"rate limited","retryAfter":"{iso}"}}}}"#),
            want: None,
            verbatim: Some(Box::leak(iso.clone().into_boxed_str())),
        },
        verbatim(
            "retryAfter duration string is preserved",
            r#"{"error":{"retryAfter":"1500ms"}}"#.into(),
            "1500ms",
        ),
        verbatim(
            "retry_after duration string is preserved",
            r#"{"retry_after":"90s"}"#.into(),
            "90s",
        ),
        case(
            "quotaResetDelay still wins",
            format!(
                r#"{{"error":{{"message":"Resets in 2m.","details":[{{"metadata":{{"quotaResetDelay":"2m0s"}}}}]}},"resets_at":{epoch_sec}}}"#
            ),
            Some(in_2m),
        ),
        case(
            "resets in prose still wins",
            r#"{"error":{"message":"Quota exceeded. Resets in 2m."},"retry_after":90}"#.into(),
            Some(in_2m),
        ),
        empty("past epoch seconds", r#"{"resets_at":1000000000}"#.into()),
        empty("zero epoch", r#"{"resets_at":0}"#.into()),
        empty("negative epoch", r#"{"resets_at":-1000}"#.into()),
        empty(
            "oversized epoch",
            r#"{"resets_at":99999999999999999999}"#.into(),
        ),
        empty("non finite epoch", r#"{"resets_at":1e999}"#.into()),
        empty(
            "epoch at the far edge of the RFC3339 range",
            r#"{"resets_at":253402300799}"#.into(),
        ),
        empty(
            "epoch a year and a day out",
            format!(
                r#"{{"resets_at":{}}}"#,
                (Utc::now()
                    + chrono::Duration::from_std(MAX_RETRY_AFTER_INSTANT).expect("horizon")
                    + chrono::Duration::hours(24))
                .timestamp()
            ),
        ),
        empty(
            "ISO string far in the future",
            r#"{"resets_at":"9999-12-31T23:59:59Z"}"#.into(),
        ),
        empty(
            "retry_after far past the horizon",
            r#"{"retry_after":31536001}"#.into(),
        ),
        empty(
            "retry_after_ms past the cap",
            r#"{"retry_after_ms":172800001}"#.into(),
        ),
        empty(
            "retry_after seconds past the cap",
            r#"{"retry_after":172800}"#.into(),
        ),
        empty("retry_after_ms zero", r#"{"retry_after_ms":0}"#.into()),
        empty(
            "retry_after_ms negative",
            r#"{"retry_after_ms":-500}"#.into(),
        ),
        empty(
            "retry_after_ms not a number",
            r#"{"retry_after_ms":"soon"}"#.into(),
        ),
        empty("empty body", String::new()),
    ]
}

// go: internal/handlers/chat/retry_after_body_test.go::TestExtractRetryAfterNumericCarriers
#[test]
fn extract_retry_after_numeric_carriers() {
    for case in numeric_cases() {
        let got = extract_retry_after(case.body.as_bytes());
        if let Some(text) = case.verbatim {
            assert_eq!(got, text, "{}", case.name);
        } else if let Some(want) = case.want {
            let instant = DateTime::parse_from_rfc3339(&got)
                .unwrap_or_else(|error| panic!("{}: {got:?} is not RFC3339: {error}", case.name))
                .with_timezone(&Utc);
            assert!(
                (instant - want).num_seconds().abs() <= 2,
                "{}: {got:?} not near {want}",
                case.name
            );
        } else {
            assert_eq!(got, "", "{}", case.name);
        }
    }
}

// go: internal/handlers/chat/retry_after_body_test.go::TestRetryAfterWaitReadsNumericCarriers
#[test]
fn retry_after_wait_reads_numeric_carriers() {
    let epoch = (Utc::now() + chrono::Duration::seconds(30)).timestamp();
    let cases = [
        (
            "resets_at epoch seconds",
            format!(r#"{{"error":{{"resets_at":{epoch}}}}}"#),
            30,
        ),
        ("retry_after_ms", r#"{"retry_after_ms":45000}"#.into(), 45),
        (
            "retry_after numeric seconds",
            r#"{"retry_after":20}"#.into(),
            20,
        ),
        (
            "retryAfter numeric seconds",
            r#"{"retryAfter":20}"#.into(),
            20,
        ),
        (
            "nested retryAfter numeric seconds",
            r#"{"error":{"retryAfter":20}}"#.into(),
            20,
        ),
    ];
    for (name, body, seconds) in cases {
        let got = retry_after_wait(&UpstreamFailure::new(429, body))
            .unwrap_or_else(|| panic!("{name}: no wait"));
        assert!(
            near(got, Duration::from_secs(seconds), Duration::from_secs(2)),
            "{name}: {got:?}"
        );
    }
}

// go: internal/handlers/chat/retry_after_body_test.go::TestRetryAfterWaitFarFutureIsNoWait
#[test]
fn retry_after_wait_far_future_is_no_wait() {
    for body in [
        r#"{"resets_at":253402300799}"#,
        r#"{"resets_at":"9999-12-31T23:59:59Z"}"#,
        r#"{"error":{"resets_at":253402300799}}"#,
    ] {
        assert_eq!(
            retry_after_wait(&UpstreamFailure::new(429, body)),
            None,
            "{body}"
        );
    }
}

// go: internal/handlers/chat/reset_delay_test.go::TestExtractResetDuration_GoogleRPCDetails
#[test]
fn extract_reset_duration_google_rpc_details() {
    let body = br#"{"error":{"code":429,"message":"Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h12m28s.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"QUOTA_EXHAUSTED","domain":"cloudcode-pa.googleapis.com","metadata":{"uiMessage":"true","model":"gemini-3.8-flash-tiered","quotaResetDelay":"1h12m28.109534319s"}}]}}"#;
    let duration = extract_reset_duration(body).expect("duration");
    assert!(duration >= Duration::from_secs(3600 + 12 * 60 + 28));
    assert!(duration <= Duration::from_secs(3600 + 12 * 60 + 29));
    assert!(!extract_retry_after(body).is_empty());
}

// go: internal/handlers/chat/reset_delay_test.go::TestExtractResetDuration_SnakeCaseMetadata
#[test]
fn extract_reset_duration_snake_case_metadata() {
    let snake = br#"{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","metadata":{"quota_reset_delay":"90s"}}]}}"#;
    assert_eq!(extract_reset_duration(snake), Some(Duration::from_secs(90)));
    let both = br#"{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","metadata":{"quotaResetDelay":"120s","quota_reset_delay":"300s"}}]}}"#;
    assert_eq!(extract_reset_duration(both), Some(Duration::from_secs(120)));
    let short = br#"{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","metadata":{"quota_reset_delay":"1s"}}]}}"#;
    assert_eq!(extract_reset_duration(short), Some(MIN_RESET_COOLDOWN));
    let long = br#"{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","metadata":{"quota_reset_delay":"720h"}}]}}"#;
    assert_eq!(extract_reset_duration(long), Some(MAX_RESET_COOLDOWN));
}

// go: internal/handlers/chat/reset_delay_test.go::TestExtractResetDuration_TextMessage
#[test]
fn extract_reset_duration_text_message() {
    let body =
        br#"{"error":{"message":"Rate limit exceeded. Resets in 45m30s. Try again later."}}"#;
    assert_eq!(
        extract_reset_duration(body),
        Some(Duration::from_secs(45 * 60 + 30))
    );
}

// go: internal/handlers/chat/reset_delay_test.go::TestExtractResetDuration_CodeBuddyDate
#[test]
fn extract_reset_duration_code_buddy_date() {
    let cst = chrono::FixedOffset::east_opt(8 * 3600).expect("offset");
    let future = (Utc::now() + chrono::Duration::minutes(25)).with_timezone(&cst);
    let stamp = future.format("%Y-%m-%d %H:%M:%S");
    let body = format!(r#"{{"code":6004,"msg":"模型超出频率限制，恢复时间 {stamp} UTC+8"}}"#);
    let duration = extract_reset_duration(body.as_bytes()).expect("duration");
    assert!(duration >= Duration::from_secs(24 * 60) && duration <= Duration::from_secs(26 * 60));
}

// go: internal/handlers/chat/reset_delay_test.go::TestExtractResetDuration_ClampingSafety
#[test]
fn extract_reset_duration_clamping_safety() {
    assert_eq!(
        extract_reset_duration(br#"{"error":{"message":"Resets in 720h."}}"#),
        Some(MAX_RESET_COOLDOWN)
    );
    assert_eq!(
        extract_reset_duration(br#"{"error":{"message":"Resets in 1s."}}"#),
        Some(MIN_RESET_COOLDOWN)
    );
}

// go: internal/handlers/chat/fallback_test.go::TestExtractErrorText_CloudflareHTML
#[test]
fn extract_error_text_cloudflare_html() {
    let html = br#"<!DOCTYPE html>
<html class="no-js" lang="en-US">
<head>
<title>Attention Required! | Cloudflare</title>
<meta charset="UTF-8" />
</head>
<body>
<h1>Attention Required!</h1>
</body>
</html>"#;
    assert!(extract_error_text(html).contains("Cloudflare WAF challenge"));
}

// go: internal/handlers/chat/rate_limit_failover_test.go::TestRetryAfterWait_Extraction
#[test]
fn retry_after_wait_extraction() {
    let http_date = (Utc::now() + chrono::Duration::seconds(46))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let past_date = (Utc::now() - chrono::Duration::minutes(1))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let iso = retry_after_body(Utc::now(), Duration::from_secs(10));
    let cases: Vec<(&str, Option<&str>, String, u64)> = vec![
        ("retryinfo detail", None, retry_info_body("120s"), 120),
        ("retryinfo in metadata", None, r#"{"error":{"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","metadata":{"retryDelay":"45s"}}]}}"#.into(), 45),
        ("header delta seconds", Some("30"), RATE_LIMITED_BODY.into(), 30),
        ("header http date", Some(http_date.as_str()), RATE_LIMITED_BODY.into(), 45),
        ("longest carrier wins", Some("30"), retry_info_body("120s"), 120),
        ("iso body field", None, iso, 10),
        ("duration body field", None, r#"{"retry_after":"90s"}"#.into(), 90),
        ("quota reset in message", None, r#"{"error":{"message":"Quota exceeded. Resets in 2m."}}"#.into(), 120),
        ("malformed header", Some("soon"), RATE_LIMITED_BODY.into(), 0),
        ("empty header", Some(""), retry_info_body("120s"), 120),
        ("past http date", Some(past_date.as_str()), RATE_LIMITED_BODY.into(), 0),
        ("zero retry delay", None, retry_info_body("0s"), 0),
        ("unparseable retry delay", None, retry_info_body("later"), 0),
        ("empty body", None, String::new(), 0),
        ("non json body", None, "<html>gateway timeout</html>".into(), 0),
        ("no carriers", None, RATE_LIMITED_BODY.into(), 0),
    ];
    for (name, header, body, want) in cases {
        let mut failure = UpstreamFailure::new(429, body);
        if let Some(value) = header {
            failure = failure.with_header("retry-after", value);
        }
        let got = retry_after_wait(&failure);
        if want == 0 {
            assert_eq!(got, None, "{name}");
        } else {
            let got = got.unwrap_or_else(|| panic!("{name}: no wait"));
            assert!(
                near(got, Duration::from_secs(want), Duration::from_secs(1)),
                "{name}: {got:?}"
            );
        }
    }
}

// go: internal/handlers/chat/rate_limit_failover_test.go::TestRetryInfoDelay_SnakeCase
#[test]
fn retry_info_delay_snake_case() {
    let ri = "type.googleapis.com/google.rpc.RetryInfo";
    let ei = "type.googleapis.com/google.rpc.ErrorInfo";
    let cases: Vec<(&str, String, u64)> = vec![
        (
            "detail snake_case",
            format!(r#"{{"error":{{"details":[{{"@type":"{ri}","retry_delay":"60s"}}]}}}}"#),
            60,
        ),
        (
            "metadata snake_case",
            format!(
                r#"{{"error":{{"details":[{{"@type":"{ri}","metadata":{{"retry_delay":"45s"}}}}]}}}}"#
            ),
            45,
        ),
        (
            "detail camelCase wins",
            format!(
                r#"{{"error":{{"details":[{{"@type":"{ri}","retryDelay":"30s","retry_delay":"90s"}}]}}}}"#
            ),
            30,
        ),
        (
            "detail snake_case fallback when camelCase invalid",
            format!(
                r#"{{"error":{{"details":[{{"@type":"{ri}","retryDelay":"invalid","retry_delay":"75s"}}]}}}}"#
            ),
            75,
        ),
        (
            "metadata snake_case fallback",
            format!(
                r#"{{"error":{{"details":[{{"@type":"{ri}","metadata":{{"retryDelay":"","retry_delay":"50s"}}}}]}}}}"#
            ),
            50,
        ),
        (
            "mixed detail snake then metadata camel",
            format!(
                r#"{{"error":{{"details":[{{"@type":"{ri}","retry_delay":"90s"}},{{"@type":"{ei}","metadata":{{"retryDelay":"30s"}}}}]}}}}"#
            ),
            30,
        ),
        (
            "mixed metadata snake then detail camel",
            format!(
                r#"{{"error":{{"details":[{{"@type":"{ei}","metadata":{{"retry_delay":"90s"}}}},{{"@type":"{ri}","retryDelay":"30s"}}]}}}}"#
            ),
            30,
        ),
        (
            "mixed both camel empty falls to snake in document order",
            format!(
                r#"{{"error":{{"details":[{{"@type":"{ri}","retry_delay":"90s"}},{{"@type":"{ei}","metadata":{{"retryDelay":"","retry_delay":"45s"}}}}]}}}}"#
            ),
            90,
        ),
    ];
    for (name, body, seconds) in cases {
        let want = Duration::from_secs(seconds);
        assert_eq!(retry_info_delay(body.as_bytes()), Some(want), "{name}");
        let failure = UpstreamFailure::new(429, body);
        assert_eq!(retry_after_wait(&failure), Some(want), "{name}");
        assert_eq!(
            retryable_cooldown_sec(429, Duration::from_secs(2), Some(&failure), ""),
            seconds as i64,
            "{name}"
        );
    }
}

// go: internal/handlers/chat/rate_limit_failover_test.go::TestRetryableCooldownSec
#[test]
fn retryable_cooldown_sec_pins_account_park() {
    let max = MAX_RESET_COOLDOWN.as_secs() as i64;
    let cases: Vec<(&str, u16, u64, Option<&str>, String, &str, i64)> = vec![
        (
            "429 without a wait falls back to the classifier",
            429,
            2,
            None,
            RATE_LIMITED_BODY.into(),
            "",
            2,
        ),
        (
            "429 retryinfo window wins",
            429,
            2,
            None,
            retry_info_body("120s"),
            "",
            120,
        ),
        (
            "429 header window wins",
            429,
            2,
            Some("30"),
            RATE_LIMITED_BODY.into(),
            "",
            30,
        ),
        (
            "429 short window shortens the lock",
            429,
            2,
            None,
            retry_info_body("1s"),
            "",
            1,
        ),
        (
            "429 nonsense window is capped",
            429,
            2,
            None,
            retry_info_body("72h"),
            "",
            max,
        ),
        (
            "deepseek-web mute is not clamped to two hours",
            429,
            2,
            Some("259200"),
            RATE_LIMITED_BODY.into(),
            "deepseek-web",
            259_200,
        ),
        (
            "503 keeps its own backoff",
            503,
            30,
            None,
            RATE_LIMITED_BODY.into(),
            "",
            30,
        ),
        (
            "503 still reads the quota reset",
            503,
            30,
            None,
            r#"{"error":{"message":"Quota exceeded. Resets in 2m."}}"#.into(),
            "",
            120,
        ),
    ];
    for (name, status, base, header, body, provider, want) in cases {
        let mut failure = UpstreamFailure::new(status, body);
        if let Some(value) = header {
            failure = failure.with_header("retry-after", value);
        }
        let got =
            retryable_cooldown_sec(status, Duration::from_secs(base), Some(&failure), provider);
        assert_eq!(got, want, "{name}");
    }
}

const BALANCE_DEAD_PARK_SEC: i64 = 24 * 60 * 60;

fn balance_dead_body(message: &str) -> String {
    format!(r#"{{"error":{{"message":"{message}"}}}}"#)
}

// go: internal/handlers/chat/retry_after_deadkey_test.go::TestRetryableCooldownSec_BalanceDeadPhrasePark
#[test]
fn retryable_cooldown_sec_balance_dead_phrase_park() {
    let cases = [
        ("insufficient credit", 403, "insufficient credit"),
        ("insufficient balance", 403, "Insufficient balance"),
        (
            "credit balance is too low",
            403,
            "Your credit balance is too low",
        ),
        ("out of credit", 403, "out of credit"),
        (
            "out of credit on a 429 ignores the rate hint",
            429,
            "out of credit",
        ),
    ];
    for (name, status, message) in cases {
        let mut failure = UpstreamFailure::new(status, balance_dead_body(message));
        if status == 429 {
            failure = failure.with_header("retry-after", "45");
        }
        assert_eq!(
            retryable_cooldown_sec(status, Duration::from_secs(2), Some(&failure), ""),
            BALANCE_DEAD_PARK_SEC,
            "{name}"
        );
    }
}

// go: internal/handlers/chat/retry_after_deadkey_test.go::TestRetryableCooldownSec_NonDeadVerdictsUnchanged
#[test]
fn retryable_cooldown_sec_non_dead_verdicts_unchanged() {
    let cases: Vec<(&str, u16, Duration, Option<&str>, String, i64)> = vec![
        (
            "quota exceeded stays the quota cooldown",
            429,
            Duration::from_secs(3600),
            None,
            balance_dead_body("quota exceeded"),
            3600,
        ),
        (
            "monthly limit stays the quota cooldown",
            403,
            Duration::from_secs(3600),
            None,
            balance_dead_body("monthly limit reached"),
            3600,
        ),
        (
            "401 keeps the classifier base",
            401,
            Duration::from_secs(120),
            None,
            balance_dead_body("invalid api key"),
            120,
        ),
        (
            "429 retry-after still wins over the base",
            429,
            Duration::from_secs(2),
            Some("45"),
            RATE_LIMITED_BODY.into(),
            45,
        ),
    ];
    for (name, status, base, header, body, want) in cases {
        let mut failure = UpstreamFailure::new(status, body);
        if let Some(value) = header {
            failure = failure.with_header("retry-after", value);
        }
        assert_eq!(
            retryable_cooldown_sec(status, base, Some(&failure), ""),
            want,
            "{name}"
        );
    }
}

// go: internal/handlers/chat/retry_after_jitter_test.go::TestAddRetryJitter
#[test]
fn add_retry_jitter_bounds() {
    assert_eq!(add_retry_jitter(Duration::ZERO), Duration::ZERO);
    let base = Duration::from_secs(1);
    for _ in 0..20 {
        let diff = add_retry_jitter(base) - base;
        assert!(
            diff >= Duration::from_millis(100) && diff <= Duration::from_millis(400),
            "{diff:?}"
        );
    }
}

// go: internal/handlers/chat/retry_after_jitter_test.go::TestPassRetry_WaitIncludesJitter
#[test]
fn pass_retry_wait_includes_jitter() {
    let pass = PassRetry {
        earliest: Duration::from_secs(1),
        rate_limited: true,
    };
    let diff = pass.wait() - Duration::from_secs(1);
    assert!(
        diff >= Duration::from_millis(100) && diff <= Duration::from_millis(400),
        "{diff:?}"
    );
}

// go: internal/handlers/chat/retry_after_jitter_test.go::TestPassRetry_WriteErrorPublishesExactSecondsWithoutJitter
#[tokio::test]
async fn pass_retry_write_error_publishes_exact_seconds_without_jitter() {
    let pass = PassRetry {
        earliest: Duration::from_secs(2),
        rate_limited: true,
    };
    let failure = UpstreamFailure::new(429, r#"{"error":{"message":"rate limited"}}"#);
    let response = pass.write_error(false, false, &failure);
    assert_eq!(response.headers().get("retry-after").expect("header"), "2");
    let body = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["error"]["retry_after"], 2);
}
