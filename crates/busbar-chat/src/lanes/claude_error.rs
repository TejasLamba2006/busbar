//! Unified rate-limit classification of a Claude failure (Go `classifyClaudeError` and its
//! helpers in `claude_fingerprint.go`): a shared-quota rejection carries an exact reset, anything
//! else that fails a 429 or a transport reset belongs to the request and parks nothing.

use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use http::HeaderMap;
use regex::Regex;

/// Caps a unified-window reset at 7d + 1h.
const MAX_WINDOW_MS: i64 = (7 * 24 * 60 * 60 + 60 * 60) * 1000;

static TRANSPORT_RESET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)ECONNRESET|EPIPE|UND_ERR_SOCKET|UND_ERR_CONNECT_TIMEOUT|ETIMEDOUT|socket hang up|other side closed|did not send response headers",
    )
    .expect("transport reset regex")
});

/// Go `claudeErrorVerdict`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeVerdict {
    /// The failure belongs to this request: rotating accounts or cooling the credential would
    /// evict a healthy connection.
    pub request_scoped: bool,
    pub resets_at_ms: i64,
    pub cooldown_ms: u64,
    pub scope: &'static str,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .trim()
}

fn status_of(headers: &HeaderMap, name: &str) -> String {
    header(headers, name).to_lowercase()
}

/// Go `isUnifiedRateLimitRejection`: the unified 5h/7d windows mark this credential rejected. An
/// overage-only rejection leaves the shared windows allowed and reads healthy for ordinary traffic.
pub fn is_unified_rate_limit_rejection(headers: &HeaderMap) -> bool {
    let status = status_of(headers, "anthropic-ratelimit-unified-status");
    let status_5h = status_of(headers, "anthropic-ratelimit-unified-5h-status");
    let status_7d = status_of(headers, "anthropic-ratelimit-unified-7d-status");
    if status_5h == "rejected" || status_7d == "rejected" {
        return true;
    }
    if status != "rejected" {
        return false;
    }
    let overage_rejected = status_of(headers, "anthropic-ratelimit-unified-7d_oi-status") == "rejected"
        || status_of(headers, "anthropic-ratelimit-unified-overage-status") == "rejected"
        || !header(headers, "anthropic-ratelimit-unified-overage-disabled-reason").is_empty()
        || status_of(headers, "anthropic-ratelimit-unified-representative-claim").contains("overage");
    let shared_allowed = |value: &str| matches!(value, "allowed" | "allowed_warning");
    !(overage_rejected && shared_allowed(&status_5h) && shared_allowed(&status_7d))
}

/// Go `parseClaudeResetValue`: small numbers are relative seconds, large ones Unix seconds, else an
/// HTTP-date or RFC 3339 instant.
fn parse_reset_value(raw: &str, now_ms: i64) -> i64 {
    let value = raw.trim();
    if value.is_empty() {
        return 0;
    }
    if let Ok(numeric) = value.parse::<f64>() {
        return if numeric < 1_000_000_000.0 {
            now_ms + (numeric * 1000.0) as i64
        } else {
            (numeric * 1000.0) as i64
        };
    }
    DateTime::parse_from_rfc2822(value)
        .or_else(|_| DateTime::parse_from_rfc3339(value))
        .map_or(0, |instant| instant.timestamp_millis())
}

/// Go `parseClaudeResetMs`: the earliest future reset across the rejected unified windows,
/// clamped to the longest window.
pub fn parse_reset_ms_at(headers: &HeaderMap, now_ms: i64) -> Option<i64> {
    if !is_unified_rate_limit_rejection(headers) {
        return None;
    }
    let rejected = |name: &str| status_of(headers, name) == "rejected";
    let mut names = vec!["retry-after"];
    if rejected("anthropic-ratelimit-unified-5h-status") {
        names.push("anthropic-ratelimit-unified-5h-reset");
    }
    if rejected("anthropic-ratelimit-unified-7d-status") {
        names.push("anthropic-ratelimit-unified-7d-reset");
    }
    if rejected("anthropic-ratelimit-unified-7d_oi-status") {
        names.push("anthropic-ratelimit-unified-7d_oi-reset");
    }
    names.push("anthropic-ratelimit-unified-reset");
    names
        .into_iter()
        .map(|name| parse_reset_value(header(headers, name), now_ms))
        .filter(|reset| *reset > now_ms)
        .min()
        .map(|earliest| earliest.min(now_ms + MAX_WINDOW_MS))
}

/// Go `classifyClaudeError`; `None` when the failure is not Claude-specific and follows the
/// generic fallback rules.
pub fn classify_claude_error_at(
    status: u16,
    error_text: &str,
    headers: &HeaderMap,
    now_ms: i64,
) -> Option<ClaudeVerdict> {
    let lower = error_text.to_lowercase();
    if status == 502 && TRANSPORT_RESET.is_match(&lower) {
        return Some(ClaudeVerdict {
            request_scoped: true,
            scope: "transport",
            ..Default::default()
        });
    }
    if status != 429 {
        return None;
    }
    if is_unified_rate_limit_rejection(headers) {
        let resets_at_ms = parse_reset_ms_at(headers, now_ms);
        let cooldown_ms = match resets_at_ms {
            Some(reset) => (reset - now_ms).max(1000) as u64,
            None => busbar_providers::errors::TRANSIENT_COOLDOWN_MS,
        };
        return Some(ClaudeVerdict {
            request_scoped: false,
            resets_at_ms: resets_at_ms.unwrap_or(0),
            cooldown_ms,
            scope: "quota",
        });
    }
    let entitlement = lower.contains("fast request rejected")
        || (lower.contains("fast")
            && (lower.contains("usage credits") || lower.contains("credits are required")));
    Some(ClaudeVerdict {
        request_scoped: true,
        scope: if entitlement { "entitlement" } else { "model" },
        ..Default::default()
    })
}

pub fn classify_claude_error(status: u16, error_text: &str, headers: &HeaderMap) -> Option<ClaudeVerdict> {
    classify_claude_error_at(status, error_text, headers, Utc::now().timestamp_millis())
}

/// What a failed `claude` attempt does to its connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeParking {
    /// Follow the generic rules.
    Generic,
    /// The failure is the request's: exclude the account for this pass, write no lock.
    Spare,
    /// Shared quota with an exact reset: park for this many seconds, uncapped by the generic clamp.
    ParkSeconds(i64),
}

/// How the walk treats a failure from `provider` (Go `fallback.go` / `combo_fallback.go`).
pub fn parking_for(provider: &str, status: u16, error_text: &str, headers: &HeaderMap) -> ClaudeParking {
    if provider != "claude" {
        return ClaudeParking::Generic;
    }
    match classify_claude_error(status, error_text, headers) {
        Some(verdict) if verdict.request_scoped => ClaudeParking::Spare,
        Some(verdict) if verdict.cooldown_ms > 0 => {
            ClaudeParking::ParkSeconds(verdict.cooldown_ms.div_ceil(1000) as i64)
        }
        _ => ClaudeParking::Generic,
    }
}
