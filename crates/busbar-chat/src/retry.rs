//! Rate-limit wait extraction and account-cooldown arithmetic (Go `fallback_retry.go`,
//! `retry_after.go`, `kiro_retry_after.go`).

use std::time::Duration;

use axum::response::{IntoResponse, Response};
use chrono::{DateTime, SecondsFormat, Utc};
use http::{HeaderMap, StatusCode, header};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::LazyLock;

pub const MIN_RESET_COOLDOWN: Duration = Duration::from_secs(5);
pub const MAX_RESET_COOLDOWN: Duration = Duration::from_secs(2 * 3600);
/// Bound on a relative retry hint: an adversarial upstream must not park an account for a week.
pub const MAX_RETRY_HINT_DELAY: Duration = Duration::from_secs(24 * 3600);
/// How far ahead an absolute reset instant may sit.
pub const MAX_RETRY_AFTER_INSTANT: Duration = Duration::from_secs(365 * 24 * 3600);
pub const MIN_RETRY_JITTER_MS: u64 = 100;
pub const MAX_RETRY_JITTER_MS: u64 = 400;
/// Longest 429 wait still worth repeating on the same client turn.
pub const BRIEF_429_RETRY_TOLERANCE: Duration = Duration::from_secs(2);
/// Longest wait a fully-failed combo pass holds the request before retrying.
pub const COMBO_RETRY_WAIT_CAP: Duration = Duration::from_secs(8);
pub const DEEPSEEK_WEB_MAX_MUTE_COOLDOWN: Duration = Duration::from_secs(7 * 24 * 3600);
pub const BILLING_HOLDOUT_COOLDOWN: Duration = Duration::from_secs(24 * 3600);
pub const BILLING_HOLDOUT_MAX_COOLDOWN: Duration = Duration::from_secs(31 * 24 * 3600);

const BALANCE_DEAD_PHRASES: [&str; 4] = [
    "insufficient credit",
    "insufficient balance",
    "credit balance is too low",
    "out of credit",
];
const KIRO_WAIT_HEADERS: [&str; 2] = ["x-amzn-kiro-ratelimit-retry-after", "x-amz-retry-after"];

static RESETS_IN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)resets?\s+in\s+([0-9hms\.]+)").expect("resets-in regex"));
static CODEBUDDY_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2}:\d{2})(?:\s*UTC\+?([0-9:]+))?")
        .expect("codebuddy date regex")
});

/// An upstream non-success answer: status, raw body and response headers (Go `UpstreamError`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpstreamFailure {
    pub status: u16,
    pub body: Vec<u8>,
    pub headers: HeaderMap,
    /// Produced by the gateway's own admission control, never by the upstream (Go `Local`).
    pub local: bool,
}

impl UpstreamFailure {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
            headers: HeaderMap::new(),
            local: false,
        }
    }

    pub fn with_header(mut self, name: &'static str, value: &str) -> Self {
        if let Ok(value) = http::HeaderValue::from_str(value) {
            self.headers.append(name, value);
        }
        self
    }

    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
    }

    /// Whether the answer says the CONVERSATION was opened by another account (free-pi's 403,
    /// Go `isConversationOwnedRefusal`): never a verdict on the credential, so it parks nothing.
    pub fn is_conversation_owned_refusal(&self) -> bool {
        busbar_executor::is_free_pi_ownership_refusal(self.status, &self.body)
    }
}

/// Go `time.ParseDuration` restricted to positive values (zero parses, negatives do not).
pub fn parse_go_duration(raw: &str) -> Option<Duration> {
    let raw = raw.strip_prefix('+').unwrap_or(raw);
    if raw == "0" {
        return Some(Duration::ZERO);
    }
    if raw.is_empty() {
        return None;
    }
    let mut rest = raw;
    let mut nanos = 0f64;
    while !rest.is_empty() {
        let number_end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if number_end == 0 {
            return None;
        }
        let number: f64 = rest[..number_end].parse().ok()?;
        rest = &rest[number_end..];
        let unit_end = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let scale = match &rest[..unit_end] {
            "ns" => 1.0,
            "us" | "µs" | "μs" => 1e3,
            "ms" => 1e6,
            "s" => 1e9,
            "m" => 6e10,
            "h" => 3.6e12,
            _ => return None,
        };
        nanos += number * scale;
        rest = &rest[unit_end..];
    }
    Some(Duration::from_nanos(nanos as u64))
}

fn parse_positive_duration(raw: &str) -> Option<Duration> {
    let raw = raw.trim().trim_end_matches('.');
    if raw.is_empty() {
        return None;
    }
    if let Some(duration) = parse_go_duration(raw) {
        return (!duration.is_zero()).then_some(duration);
    }
    let seconds: u64 = raw.parse().ok()?;
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

pub fn ceil_seconds(duration: Duration) -> i64 {
    if duration.is_zero() {
        return 0;
    }
    duration.as_secs() as i64 + i64::from(duration.subsec_nanos() > 0)
}

fn until(target: DateTime<Utc>) -> Option<Duration> {
    (target - Utc::now()).to_std().ok().filter(|d| !d.is_zero())
}

fn rfc3339(target: DateTime<Utc>) -> String {
    target.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Human-readable error text from an upstream error body ("" when none).
pub fn extract_error_text(body: &[u8]) -> String {
    if let Ok(Value::Object(parsed)) = serde_json::from_slice::<Value>(body) {
        let error = parsed.get("error").and_then(Value::as_object);
        let text = |map: Option<&Map<String, Value>>, key: &str| {
            map.and_then(|map| map.get(key))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let mut parts = Vec::new();
        let message = text(error, "message");
        if !message.is_empty() {
            parts.push(message);
        } else {
            let top = text(Some(&parsed), "message");
            if !top.is_empty() {
                parts.push(top);
            }
        }
        let status = text(error, "status");
        if !status.is_empty() {
            parts.push(status);
        }
        if let Some(details) = error
            .and_then(|error| error.get("details"))
            .and_then(Value::as_array)
        {
            parts.extend(
                details
                    .iter()
                    .filter_map(|detail| detail.get("reason").and_then(Value::as_str))
                    .filter(|reason| !reason.is_empty())
                    .map(str::to_owned),
            );
        }
        let code = [error.and_then(|e| e.get("code")), parsed.get("code")]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .find(|code| !code.is_empty());
        if let Some(code) = code {
            parts.push(code.to_owned());
        }
        if !parts.is_empty() {
            return parts.join(" ");
        }
    }
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.starts_with("<!DOCTYPE html") || trimmed.starts_with("<html") {
        let lower = trimmed.to_lowercase();
        if lower.contains("cloudflare") || lower.contains("attention required") {
            return "Cloudflare WAF challenge (Attention Required!): check User-Agent or network proxy"
                .into();
        }
        if let Some(start) = lower.find("<title>")
            && let Some(end) = lower[start..].find("</title>")
        {
            return format!(
                "upstream returned HTML: {}",
                trimmed[start + 7..start + end].trim()
            );
        }
        return "upstream returned HTML error page".into();
    }
    String::new()
}

pub fn clamp_reset_duration(duration: Duration) -> Duration {
    duration.clamp(MIN_RESET_COOLDOWN, MAX_RESET_COOLDOWN)
}

fn reset_from_prose(text: &str) -> Option<Duration> {
    let captures = RESETS_IN.captures(text)?;
    let duration = parse_go_duration(captures[1].trim_end_matches('.'))?;
    (!duration.is_zero()).then_some(duration)
}

/// Structured reset duration from an error payload: Google RPC `quotaResetDelay`, "Resets in ..."
/// prose or a CodeBuddy date, clamped to [5s, 2h].
pub fn extract_reset_duration(body: &[u8]) -> Option<Duration> {
    if body.is_empty() {
        return None;
    }
    if let Some((message, delays)) = rpc_reset_fields(body) {
        for delay in delays {
            if let Some(duration) = parse_go_duration(delay.trim_end_matches('.'))
                && !duration.is_zero()
            {
                return Some(clamp_reset_duration(duration));
            }
        }
        if let Some(duration) = reset_from_prose(&message) {
            return Some(clamp_reset_duration(duration));
        }
    }
    let text = String::from_utf8_lossy(body);
    if let Some(duration) = reset_from_prose(&text) {
        return Some(clamp_reset_duration(duration));
    }
    let captures = CODEBUDDY_DATE.captures(&text)?;
    let mut offset = "+08:00".to_owned();
    if let Some(zone) = captures.get(3).map(|zone| zone.as_str()) {
        if !zone.contains(':') {
            if let Ok(hours) = zone.parse::<i64>() {
                offset = format!("+{hours:02}:00");
            }
        } else if !zone.starts_with(['+', '-']) {
            offset = format!("+{zone}");
        } else {
            offset = zone.to_owned();
        }
    }
    let stamp = format!("{}T{}{}", &captures[1], &captures[2], offset);
    let target = DateTime::parse_from_rfc3339(&stamp)
        .ok()?
        .with_timezone(&Utc);
    until(target).map(clamp_reset_duration)
}

/// `(error.message, details[*].metadata.quotaResetDelay|quota_reset_delay)` when the body
/// decodes into the strict Go shape (metadata must be a string map).
fn rpc_reset_fields(body: &[u8]) -> Option<(String, Vec<String>)> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let root = parsed.as_object()?;
    let error = match root.get("error") {
        None | Some(Value::Null) => return Some((String::new(), Vec::new())),
        Some(Value::Object(error)) => error,
        Some(_) => return None,
    };
    let message = match error.get("message") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(message)) => message.clone(),
        Some(_) => return None,
    };
    let mut delays = Vec::new();
    match error.get("details") {
        None | Some(Value::Null) => {}
        Some(Value::Array(details)) => {
            for detail in details {
                let metadata = match detail.get("metadata") {
                    None | Some(Value::Null) => continue,
                    Some(Value::Object(metadata)) => metadata,
                    Some(_) => return None,
                };
                if metadata.values().any(|value| !value.is_string()) {
                    return None;
                }
                let text = |key: &str| metadata.get(key).and_then(Value::as_str).unwrap_or("");
                let delay = if text("quotaResetDelay").is_empty() {
                    text("quota_reset_delay")
                } else {
                    text("quotaResetDelay")
                };
                if !delay.is_empty() {
                    delays.push(delay.to_owned());
                }
            }
        }
        Some(_) => return None,
    }
    Some((message, delays))
}

/// A JSON number rendered as whole units plus its fractional digits; rejects anything that
/// is not a finite positive number ("1e999", "-1", "soon").
fn retry_after_number(raw: &Value) -> Option<(i64, String)> {
    let text = match raw {
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    number_parts(&text)
}

fn number_parts(text: &str) -> Option<(i64, String)> {
    let float: f64 = text.parse().ok()?;
    if !float.is_finite() || float <= 0.0 {
        return None;
    }
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    let seconds: i64 = whole.parse().ok()?;
    (seconds > 0).then(|| (seconds, frac.to_owned()))
}

fn retry_after_instant_string(instant: DateTime<Utc>) -> Option<String> {
    let now = Utc::now();
    if instant <= now || (instant - now).to_std().ok()? > MAX_RETRY_AFTER_INSTANT {
        return None;
    }
    Some(rfc3339(instant))
}

fn epoch_instant(raw: &Value) -> Option<String> {
    let (mut seconds, frac) = match raw {
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            number_parts(text)?
        }
        other => retry_after_number(other)?,
    };
    if seconds >= 1_000_000_000_000 {
        seconds /= 1000;
    }
    let mut instant = DateTime::<Utc>::from_timestamp(seconds, 0)?;
    if !frac.is_empty()
        && let Ok(nanos) = frac.parse::<i64>()
    {
        instant += chrono::Duration::nanoseconds(nanos);
    }
    retry_after_instant_string(instant)
}

fn reset_instant(raw: &Value) -> Option<String> {
    if let Value::String(text) = raw {
        let text = text.trim();
        if let Ok(instant) = DateTime::parse_from_rfc3339(text) {
            return retry_after_instant_string(instant.with_timezone(&Utc));
        }
        return epoch_instant(&Value::String(text.to_owned()));
    }
    epoch_instant(raw)
}

fn delay_instant(raw: &Value, unit_nanos: u64) -> Option<String> {
    let (seconds, frac) = match raw {
        Value::String(text) => number_parts(text.trim())?,
        other => retry_after_number(other)?,
    };
    let mut nanos = u128::from(seconds as u64) * u128::from(unit_nanos);
    if !frac.is_empty()
        && let Ok(scaled) = frac.parse::<u128>()
    {
        nanos += scaled * u128::from(unit_nanos) / 10u128.pow(frac.len() as u32);
    }
    if nanos == 0 || nanos > MAX_RETRY_HINT_DELAY.as_nanos() {
        return None;
    }
    Some(rfc3339(
        Utc::now() + chrono::Duration::nanoseconds(nanos as i64),
    ))
}

fn field<'a>(map: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    map.and_then(|map| map.get(key)).filter(|v| !v.is_null())
}

/// A retry-after instant (RFC3339) from an upstream error body; quota-reset forms win, then
/// resetsAt/retryAfter/retry_after_ms/retry_after carriers. "" when nothing usable.
pub fn extract_retry_after(body: &[u8]) -> String {
    if let Some(duration) = extract_reset_duration(body) {
        return rfc3339(Utc::now() + chrono::Duration::from_std(duration).unwrap_or_default());
    }
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    let error = match root.get("error") {
        None | Some(Value::Null) => None,
        Some(Value::Object(error)) => Some(error),
        Some(_) => return String::new(),
    };
    let scopes = [Some(&root), error];
    // An absolute instant beats a relative delay.
    for scope in scopes {
        for key in ["resetsAt", "resets_at"] {
            if let Some(value) = field(scope, key)
                && let Some(instant) = reset_instant(value)
            {
                return instant;
            }
        }
    }
    for scope in scopes {
        for key in ["retryAfter", "retry_after"] {
            if let Some(Value::String(text)) = field(scope, key)
                && !text.trim().is_empty()
            {
                return text.clone();
            }
        }
    }
    for scope in scopes {
        for key in ["retryAfterMs", "retry_after_ms"] {
            if let Some(value) = field(scope, key)
                && let Some(instant) = delay_instant(value, 1_000_000)
            {
                return instant;
            }
        }
    }
    for key in ["retry_after", "retryAfter"] {
        for scope in scopes {
            if let Some(value) = field(scope, key)
                && let Some(instant) = delay_instant(value, 1_000_000_000)
            {
                return instant;
            }
        }
    }
    String::new()
}

/// "reset after 2m 30s" for an RFC3339 instant; "" when empty/unparseable.
pub fn format_retry_after(iso: &str) -> String {
    if iso.is_empty() {
        return String::new();
    }
    let Ok(parsed) = DateTime::parse_from_rfc3339(iso) else {
        return String::new();
    };
    let Some(remaining) = until(parsed.with_timezone(&Utc)) else {
        return "reset after 0s".into();
    };
    let total = ceil_seconds(remaining);
    let (hours, minutes, seconds) = (total / 3600, (total % 3600) / 60, total % 60);
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format!("{seconds}s"));
    }
    format!("reset after {}", parts.join(" "))
}

/// RFC 9110 `Retry-After`: delta-seconds or an HTTP-date.
pub fn parse_retry_after_header(value: &str) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.parse::<i64>() {
        return (seconds > 0).then(|| Duration::from_secs(seconds as u64));
    }
    let date = DateTime::parse_from_rfc2822(value)
        .map(|date| date.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(value, "%A, %d-%b-%y %H:%M:%S GMT")
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(value, "%a %b %e %H:%M:%S %Y"))
                .map(|naive| naive.and_utc())
        })
        .ok()?;
    until(date)
}

/// A Retry-After carried in a JSON body: RFC3339, epoch seconds/ms, Go duration or bare seconds.
pub fn parse_retry_after_value(value: &str) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(instant) = DateTime::parse_from_rfc3339(value) {
        return until(instant.with_timezone(&Utc));
    }
    if value.len() >= 10 && value.bytes().all(|b| b.is_ascii_digit()) {
        let instant = epoch_instant(&Value::String(value.to_owned()))?;
        let instant = DateTime::parse_from_rfc3339(&instant).ok()?;
        return until(instant.with_timezone(&Utc));
    }
    parse_positive_duration(value)
}

/// `google.rpc.RetryInfo` wait (`retryDelay` before `retry_delay`, detail before metadata).
pub fn retry_info_delay(body: &[u8]) -> Option<Duration> {
    if body.is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let details = parsed.get("error")?.get("details")?.as_array()?;
    for keys in [["retryDelay", "retryDelay"], ["retry_delay", "retry_delay"]] {
        for detail in details {
            let metadata = detail.get("metadata");
            for source in [Some(detail), metadata] {
                if let Some(text) = source
                    .and_then(|source| source.get(keys[0]))
                    .and_then(Value::as_str)
                    && let Some(duration) = parse_positive_duration(text)
                {
                    return Some(duration);
                }
            }
        }
    }
    None
}

fn parse_kiro_milliseconds(value: &str) -> Option<Duration> {
    let millis: f64 = value.trim().parse().ok()?;
    if !millis.is_finite() || millis <= 0.0 {
        return None;
    }
    let duration = Duration::from_nanos((millis * 1e6) as u64);
    (!duration.is_zero() && duration <= MAX_RETRY_HINT_DELAY).then_some(duration)
}

fn kiro_body_wait(body: &[u8]) -> Option<Duration> {
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(body) else {
        return None;
    };
    let error = root.get("error").and_then(Value::as_object);
    for scope in [Some(&root), error] {
        let Some(raw) = field(scope, "retryAfterMilliseconds") else {
            continue;
        };
        let (seconds, frac) = match raw {
            Value::String(text) => match number_parts(text.trim()) {
                Some(parts) => parts,
                None => continue,
            },
            other => match retry_after_number(other) {
                Some(parts) => parts,
                None => continue,
            },
        };
        let mut nanos = u128::from(seconds as u64) * 1_000_000;
        if !frac.is_empty()
            && let Ok(scaled) = frac.parse::<u128>()
        {
            nanos += scaled * 1_000_000 / 10u128.pow(frac.len() as u32);
        }
        if nanos > 0 && nanos <= MAX_RETRY_HINT_DELAY.as_nanos() {
            return Some(Duration::from_nanos(nanos as u64));
        }
    }
    None
}

/// The longest wait Kiro named in its own carriers.
pub fn kiro_wait_delay(failure: &UpstreamFailure) -> Option<Duration> {
    let mut longest = Duration::ZERO;
    for name in KIRO_WAIT_HEADERS {
        if let Some(wait) = parse_kiro_milliseconds(failure.header(name)) {
            longest = longest.max(wait);
        }
    }
    if let Some(wait) = kiro_body_wait(&failure.body) {
        longest = longest.max(wait);
    }
    (!longest.is_zero()).then_some(longest)
}

/// How long the upstream asked the client to wait; the longest of every carrier wins.
pub fn retry_after_wait(failure: &UpstreamFailure) -> Option<Duration> {
    [
        parse_retry_after_header(failure.header("retry-after")),
        retry_info_delay(&failure.body),
        kiro_wait_delay(failure),
        parse_retry_after_value(&extract_retry_after(&failure.body)),
    ]
    .into_iter()
    .flatten()
    .filter(|wait| !wait.is_zero())
    .max()
}

/// Retry-After value published to the caller: the upstream's own header, else a Kiro wait in
/// whole seconds, else "".
pub fn client_retry_after(failure: &UpstreamFailure) -> String {
    let own = failure.header("retry-after");
    if !own.is_empty() {
        return own.to_owned();
    }
    kiro_wait_delay(failure)
        .map(|wait| ceil_seconds(wait).max(1).to_string())
        .unwrap_or_default()
}

pub fn is_retry_after_eligible_status(status: u16) -> bool {
    matches!(status, 429 | 503)
}

/// `base` plus 100-400ms of jitter; zero stays zero.
pub fn add_retry_jitter(duration: Duration) -> Duration {
    if duration.is_zero() {
        return duration;
    }
    use rand::Rng;
    let jitter = rand::rng().random_range(MIN_RETRY_JITTER_MS..MAX_RETRY_JITTER_MS);
    duration + Duration::from_millis(jitter)
}

pub fn max_cooldown_for(provider: &str) -> Duration {
    if provider == "deepseek-web" {
        DEEPSEEK_WEB_MAX_MUTE_COOLDOWN
    } else {
        MAX_RESET_COOLDOWN
    }
}

/// How long to hold a fully-failed combo pass before repeating it (0 = do not repeat).
pub fn combo_pass_retry_wait(earliest: Duration, rate_limited: bool) -> Duration {
    let limit = if rate_limited {
        BRIEF_429_RETRY_TOLERANCE
    } else {
        COMBO_RETRY_WAIT_CAP
    };
    if earliest.is_zero() || earliest > limit {
        Duration::ZERO
    } else {
        earliest
    }
}

pub fn is_balance_dead_message(body: &[u8]) -> bool {
    let message = extract_error_text(body).to_lowercase();
    BALANCE_DEAD_PHRASES
        .iter()
        .any(|phrase| message.contains(phrase))
}

/// Seconds a failed account stays out of rotation, given the classifier's own backoff.
pub fn retryable_cooldown_sec(
    status: u16,
    base: Duration,
    failure: Option<&UpstreamFailure>,
    provider: &str,
) -> i64 {
    if status == 402 {
        return match failure.and_then(retry_after_wait) {
            Some(wait) => ceil_seconds(wait.min(BILLING_HOLDOUT_MAX_COOLDOWN)),
            None => ceil_seconds(BILLING_HOLDOUT_COOLDOWN),
        };
    }
    let body = failure.map_or(&[][..], |failure| failure.body.as_slice());
    if is_balance_dead_message(body) {
        return ceil_seconds(BILLING_HOLDOUT_COOLDOWN);
    }
    let mut cooldown = base;
    if status == 429 {
        if let Some(wait) = failure.and_then(retry_after_wait) {
            cooldown = wait;
        }
    } else if let Some(duration) = extract_reset_duration(body) {
        cooldown = duration;
    }
    ceil_seconds(cooldown.min(max_cooldown_for(provider)))
}

/// Rate-limit bookkeeping for one combo pass.
#[derive(Clone, Copy, Debug, Default)]
pub struct PassRetry {
    pub earliest: Duration,
    pub rate_limited: bool,
}

impl PassRetry {
    pub fn note(&mut self, failure: &UpstreamFailure) {
        if failure.status == 429 {
            self.rate_limited = true;
        }
        if let Some(wait) = retry_after_wait(failure)
            && (self.earliest.is_zero() || wait < self.earliest)
        {
            self.earliest = wait;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Hold before repeating the pass, with jitter; zero when the pass must not repeat.
    pub fn wait(&self) -> Duration {
        add_retry_jitter(combo_pass_retry_wait(self.earliest, self.rate_limited))
    }

    /// The body the client sees for `last`, with the pass's earliest reset published as a message
    /// suffix and `reset_at`/`retry_after` fields (and that wait in whole seconds for the
    /// Retry-After header). Without a usable reset, or for a status that is not rate-limit-class,
    /// the upstream body is forwarded untouched.
    pub fn error_body(&self, last: &UpstreamFailure) -> (Vec<u8>, Option<i64>) {
        if self.earliest.is_zero() || !is_retry_after_eligible_status(last.status) {
            return (last.body.clone(), None);
        }
        let seconds = ceil_seconds(self.earliest).max(1);
        let retry_at = Utc::now() + chrono::Duration::from_std(self.earliest).unwrap_or_default();
        let human = format_retry_after(&rfc3339(retry_at));
        if let Ok(Value::Object(mut root)) = serde_json::from_slice::<Value>(&last.body)
            && let Some(Value::Object(error)) = root.get_mut("error")
            && let Some(message) = error
                .get("message")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
        {
            error.insert("message".into(), format!("{message} ({human})").into());
            error.insert("reset_at".into(), rfc3339(retry_at).into());
            error.insert("retry_after".into(), seconds.into());
            let updated = serde_json::to_vec(&root).unwrap_or_else(|_| last.body.clone());
            return (updated, Some(seconds));
        }
        (last.body.clone(), Some(seconds))
    }

    /// Answer the client with `last`, publishing the pass's earliest reset via the Retry-After
    /// header, a message suffix and `reset_at`/`retry_after` body fields.
    pub fn write_error(
        &self,
        stream: bool,
        responses_client: bool,
        last: &UpstreamFailure,
    ) -> Response {
        let status = StatusCode::from_u16(last.status).unwrap_or(StatusCode::BAD_GATEWAY);
        if stream {
            let mut body = Vec::new();
            if responses_client
                && let Some(error) = serde_json::from_slice::<Value>(&last.body)
                    .ok()
                    .and_then(|v| v.get("error").cloned())
                    .filter(|error| {
                        error.get("code").and_then(Value::as_str) == Some("context_length_exceeded")
                    })
            {
                body.extend_from_slice(
                    busbar_translator::responses::format_responses_failed_sse(&error).as_bytes(),
                );
                return (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    body,
                )
                    .into_response();
            }
            body.extend_from_slice(b"data: ");
            body.extend_from_slice(&last.body);
            body.extend_from_slice(b"\n\ndata: [DONE]\n\n");
            return (status, [(header::CONTENT_TYPE, "text/event-stream")], body).into_response();
        }
        let json = [(header::CONTENT_TYPE, "application/json")];
        let (body, retry_after) = self.error_body(last);
        match retry_after {
            Some(seconds) => (
                status,
                json,
                [(header::RETRY_AFTER, seconds.to_string())],
                body,
            )
                .into_response(),
            None => (status, json, body).into_response(),
        }
    }
}
