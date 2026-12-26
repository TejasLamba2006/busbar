//! OpenCode free-tier refusals (Go `isOpencodeFreeTierRefusal`, `opencodeClosureError`).
//!
//! The gate answers a 403 `FreeTierError` when it is not serving free traffic from this egress,
//! and a 429 `FreeUsageLimitError` once the free budget is spent. Neither says anything about the
//! caller's credentials, so the failover walk neither cools the account down nor forwards the
//! body verbatim: the failure that survives the walk is reported as a classified 429/503/...
//! with a Retry-After.

use serde_json::json;

use crate::retry::{UpstreamFailure, extract_error_text, max_cooldown_for, retry_after_wait};

/// Go `isOpencodeFreeTierRefusal`.
pub fn is_free_tier_refusal(provider: &str, failure: &UpstreamFailure) -> bool {
    matches!(
        provider,
        "opencode" | "opencode-zen" | "opencode-go" | "opencode-acp"
    ) && match failure.status {
        403 => contains(&failure.body, b"FreeTierError"),
        429 => contains(&failure.body, b"FreeUsageLimitError"),
        _ => false,
    }
}

/// Whether `failure` is the answer [`closure_failure`] produced, so a caller that sees only the
/// finished walk does not cool anything down over it.
pub fn is_closure_failure(failure: &UpstreamFailure) -> bool {
    serde_json::from_slice::<serde_json::Value>(&failure.body)
        .ok()
        .and_then(|body| {
            body.pointer("/error/type")
                .and_then(serde_json::Value::as_str)
                .map(|kind| kind.starts_with("free_tier_"))
        })
        .unwrap_or(false)
}

/// Go `opencodeClosureError`: a refusal that survived the retries becomes a classified answer;
/// any other failure is returned unchanged.
pub fn closure_failure(provider: &str, failure: UpstreamFailure) -> UpstreamFailure {
    if !is_free_tier_refusal(provider, &failure) {
        return failure;
    }
    let (status, kind, message, mut retry_after) = classify(provider, &failure.body);
    // The gate announces a spent allowance's real reset in Retry-After; a carrier beats the guess.
    if let Some(wait) = retry_after_wait(&failure) {
        retry_after = wait.min(max_cooldown_for("opencode")).as_secs_f64().ceil() as u64;
    }
    let body = json!({"error": {"message": message, "type": kind, "code": status}});
    let mut closed = UpstreamFailure::new(status, body.to_string());
    closed = closed.with_header("content-type", "application/json");
    if retry_after > 0 {
        closed = closed.with_header("retry-after", &retry_after.to_string());
    }
    closed
}

/// Go `classifyOpencodeFreeTierRefusal`: `(status, error type, message, retry-after seconds)`.
fn classify(provider: &str, body: &[u8]) -> (u16, &'static str, String, u64) {
    let lower = extract_error_text(body).to_lowercase();
    let token = String::from_utf8_lossy(body).to_lowercase();
    let has = |needle: &str| lower.contains(needle);
    if has("not available in your country")
        || has("country_blocked")
        || has("country not allowed")
        || has("region")
    {
        (
            403,
            "free_tier_region_blocked",
            format!(
                "OpenCode's free tier is not available in your region ({provider}). Route through a proxy pool in a supported country."
            ),
            0,
        )
    } else if token.contains("freeusagelimiterror")
        || has("rate limit")
        || has("too many requests")
        || has("quota")
        || has("usage limit")
    {
        (
            429,
            "free_tier_quota_exhausted",
            format!(
                "OpenCode free tier rate limit or quota exceeded for this egress. Retry in about 60s, rotate proxy pool, or use a paid {provider} key."
            ),
            60,
        )
    } else if has("upgrade required")
        || has("upgrade_required")
        || has("client version")
        || has("version deprecated")
    {
        (
            426,
            "free_tier_upgrade_required",
            "OpenCode client version is deprecated or requires upgrade.".into(),
            0,
        )
    } else if has("detect abuse traffic")
        || has("abuse")
        || (has("free models aren't available") && has("from your current network"))
    {
        (
            503,
            "free_tier_abuse_detected",
            "OpenCode free tier gateway flagged abuse traffic on this egress. Route through a clean residential/ISP proxy pool, or retry in about 30s.".into(),
            30,
        )
    } else {
        (
            503,
            "free_tier_unavailable",
            format!(
                "OpenCode's free tier is not serving requests right now. This is an upstream condition rather than a problem with your request or credentials. Retry in about 30s, or use a paid {provider} key or another provider."
            ),
            30,
        )
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREE_TIER: &str = r#"{"error":{"type":"FreeTierError","message":"free tier can only be used from within OpenCode"}}"#;

    #[test]
    fn a_free_tier_403_is_reported_as_unavailable_with_retry_after() {
        let closed = closure_failure("opencode", UpstreamFailure::new(403, FREE_TIER));
        assert_eq!(closed.status, 503);
        let body = String::from_utf8(closed.body.clone()).unwrap();
        assert!(body.contains("free_tier_unavailable") && !body.contains("FreeTierError"));
        assert_eq!(crate::retry::client_retry_after(&closed), "30");
        assert!(is_closure_failure(&closed));
    }

    #[test]
    fn the_gates_own_retry_after_beats_the_classifier_guess() {
        let refused = UpstreamFailure::new(
            429,
            r#"{"type":"error","error":{"type":"FreeUsageLimitError","message":"Free usage limit reached"}}"#,
        )
        .with_header("retry-after", "120");
        let closed = closure_failure("opencode-zen", refused);
        assert_eq!(closed.status, 429);
        assert_eq!(crate::retry::client_retry_after(&closed), "120");
    }

    #[test]
    fn other_failures_and_providers_pass_through() {
        let plain = UpstreamFailure::new(403, r#"{"error":"forbidden"}"#);
        assert_eq!(closure_failure("opencode", plain.clone()), plain);
        let other = UpstreamFailure::new(403, FREE_TIER);
        assert_eq!(closure_failure("openai", other.clone()), other);
    }
}
