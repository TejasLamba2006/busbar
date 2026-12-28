//! Go `opencode_closure_test.go`: the OpenCode free-tier gate's refusals and their classification.

use busbar_chat::opencode_closure::{closure_failure, is_free_tier_refusal};
use busbar_chat::retry::{UpstreamFailure, client_retry_after};
use serde_json::Value;

fn retry_after(failure: &UpstreamFailure) -> String {
    failure
        .headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned()
}

// go: internal/handlers/chat/opencode_closure_test.go::TestOpencodeClosureError_ClassifiesVariants
#[test]
fn classifies_variants() {
    let cases = [
        (
            "generic free tier refusal",
            "opencode",
            403,
            r#"{"error":{"type":"FreeTierError","message":"OpenCode's free tier can only be used from within OpenCode."}}"#,
            503,
            "free_tier_unavailable",
            "30",
        ),
        (
            "region blocked",
            "opencode",
            403,
            r#"{"error":{"type":"FreeTierError","message":"This service is not available in your country"}}"#,
            403,
            "free_tier_region_blocked",
            "",
        ),
        (
            "usage limit reached (real 429 shape)",
            "opencode",
            429,
            r#"{"type":"error","error":{"type":"FreeUsageLimitError","message":"Free usage limit reached. Subscribe to OpenCode Go to keep going: https://opencode.ai/go"}}"#,
            429,
            "free_tier_quota_exhausted",
            "60",
        ),
        (
            "rate limit / quota exceeded",
            "opencode-zen",
            403,
            r#"{"error":{"type":"FreeTierError","message":"FreeUsageLimitError: rate limit exceeded for today"}}"#,
            429,
            "free_tier_quota_exhausted",
            "60",
        ),
        (
            "upgrade required",
            "opencode-go",
            403,
            r#"{"error":{"type":"FreeTierError","message":"Upgrade Required: please update your client version"}}"#,
            426,
            "free_tier_upgrade_required",
            "",
        ),
        (
            "abuse traffic detected",
            "opencode",
            403,
            r#"{"error":{"type":"FreeTierError","message":"Forbidden, OpenCode Free Model Gateway Detect Abuse Traffic"}}"#,
            503,
            "free_tier_abuse_detected",
            "30",
        ),
    ];
    for (name, provider, status, body, want_status, want_type, want_retry) in cases {
        let closed = closure_failure(provider, UpstreamFailure::new(status, body));
        assert_eq!(closed.status, want_status, "{name}");
        let parsed: Value = serde_json::from_slice(&closed.body).expect(name);
        assert_eq!(parsed["error"]["type"], want_type, "{name}");
        assert_eq!(parsed["error"]["code"], want_status, "{name}");
        assert_eq!(retry_after(&closed), want_retry, "{name}");
    }
}

// go: internal/handlers/chat/opencode_closure_test.go::TestOpencodeClosureError_NonOpencodePassesThrough
#[test]
fn non_opencode_passes_through() {
    let original = UpstreamFailure::new(
        403,
        r#"{"error":{"type":"FreeTierError","message":"not allowed"}}"#,
    );
    assert_eq!(closure_failure("claude", original.clone()), original);
}

// go: internal/handlers/chat/opencode_closure_test.go::TestOpencodeClosureError_NonFreeTierErrorPassesThrough
#[test]
fn non_free_tier_error_passes_through() {
    let original = UpstreamFailure::new(
        403,
        r#"{"error":{"type":"AuthError","message":"invalid token"}}"#,
    );
    assert_eq!(closure_failure("opencode", original.clone()), original);
}

// go: internal/handlers/chat/opencode_closure_test.go::TestOpencodeFreeTierRefusal_ClassifiesGateShapes
#[test]
fn free_tier_refusal_classifies_gate_shapes() {
    let cases = [
        ("403 free tier error", "opencode", 403, r#"{"error":{"type":"FreeTierError","message":"free tier can only be used from within OpenCode"}}"#, true),
        ("429 free usage limit", "opencode", 429, r#"{"type":"error","error":{"type":"FreeUsageLimitError","message":"Free usage limit reached. Subscribe to OpenCode Go to keep going: https://opencode.ai/go"}}"#, true),
        ("429 free usage limit on zen lane", "opencode-zen", 429, r#"{"error":{"type":"FreeUsageLimitError","message":"Free usage limit reached."}}"#, true),
        ("429 free usage limit on the ACP lane", "opencode-acp", 429, r#"{"error":{"message":"opencode-acp: free tier refused this egress (FreeUsageLimitError): opencode-acp free tier limit reached for this egress"}}"#, true),
        ("429 without the usage-limit token on the ACP lane is a real rate limit", "opencode-acp", 429, r#"{"error":{"message":"opencode-acp: opencode-acp quota exhausted: too many requests"}}"#, false),
        ("429 without the usage-limit token is a real rate limit", "opencode", 429, r#"{"error":{"type":"RateLimitError","message":"too many requests"}}"#, false),
        ("403 without the free-tier token stays on the normal path", "opencode", 403, r#"{"error":{"type":"AuthError","message":"invalid token"}}"#, false),
        ("other provider 429 untouched", "claude", 429, r#"{"error":{"type":"FreeUsageLimitError","message":"Free usage limit reached."}}"#, false),
        ("other provider 403 untouched", "antigravity", 403, r#"{"error":{"type":"FreeTierError","message":"free tier"}}"#, false),
    ];
    for (name, provider, status, body, want) in cases {
        let failure = UpstreamFailure::new(status, body);
        assert_eq!(is_free_tier_refusal(provider, &failure), want, "{name}");
    }
}

// go: internal/handlers/chat/opencode_closure_test.go::TestOpencodeClosureError_RealRateLimitPassesThrough
#[test]
fn real_rate_limit_passes_through() {
    let original = UpstreamFailure::new(
        429,
        r#"{"error":{"type":"RateLimitError","message":"too many requests"}}"#,
    );
    assert_eq!(
        closure_failure("opencode", original.clone()),
        original,
        "a non-free-tier 429 is forwarded untouched"
    );
}

const USAGE_LIMIT: &str =
    r#"{"error":{"type":"FreeUsageLimitError","message":"Free usage limit reached."}}"#;

// go: internal/handlers/chat/opencode_closure_test.go::TestOpencodeClosureError_PrefersUpstreamRetryAfter
#[test]
fn prefers_upstream_retry_after() {
    let in_90_minutes = (chrono::Utc::now() + chrono::Duration::minutes(90))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let cases: [(&str, Option<&str>, Option<String>); 4] = [
        ("header delta-seconds wins", Some("3600"), Some("3600".into())),
        ("http-date is honoured", Some(&in_90_minutes), None),
        ("no carrier keeps the estimate", None, Some("60".into())),
        ("unparseable header keeps the estimate", Some("soon"), Some("60".into())),
    ];
    for (name, header, want) in cases {
        let mut original = UpstreamFailure::new(429, USAGE_LIMIT);
        if let Some(value) = header {
            original = original.with_header("retry-after", value);
        }
        let closed = closure_failure("opencode", original);
        let got = client_retry_after(&closed);
        match want {
            Some(want) => assert_eq!(got, want, "{name}"),
            // The date carrier counts down by the second the test took.
            None => {
                let seconds: i64 = got.parse().unwrap_or_else(|_| panic!("{name}: {got:?}"));
                assert!((5395..=5400).contains(&seconds), "{name}: {seconds}s");
            }
        }
    }
}

// go: internal/handlers/chat/opencode_closure_test.go::TestOpencodeClosureError_ClampsTheUpstreamCarrier
#[test]
fn clamps_the_upstream_carrier() {
    let original =
        UpstreamFailure::new(429, USAGE_LIMIT).with_header("retry-after", "999999");
    let closed = closure_failure("opencode", original);
    assert_eq!(retry_after(&closed), "7200", "the 2h ceiling");
}
