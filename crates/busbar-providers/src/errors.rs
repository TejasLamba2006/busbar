//! Upstream error classification and AWS EventStream decoding.
use std::io::{self, Read};

/// Default transient cooldown for unmatched failures, in milliseconds.
pub const TRANSIENT_COOLDOWN_MS: u64 = 30_000;
/// Cooldown for exhausted quota or credits, in milliseconds.
pub const QUOTA_EXHAUSTED_COOLDOWN_MS: u64 = 3_600_000;
/// AWS EventStream maximum complete frame size.
pub const MAX_EVENTSTREAM_MESSAGE_BYTES: usize = 24 * 1024 * 1024;
/// AWS EventStream maximum header block size.
pub const MAX_EVENTSTREAM_HEADERS_BYTES: usize = 128 * 1024;
const BASE_BACKOFF_MS: u64 = 2_000;
const MAX_BACKOFF_MS: u64 = 300_000;
const MAX_BACKOFF_LEVEL: u32 = 15;
const MIN_FRAME: usize = 16;

/// Error verdict for one upstream response.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ErrorClassification {
    pub should_fallback: bool,
    pub cooldown_ms: u64,
    pub new_backoff_level: u32,
    pub model_scoped: bool,
}

/// Provider-independent or provider-specific error rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ErrorRule {
    pub text: &'static str,
    pub status: u16,
    pub cooldown_ms: u64,
    pub backoff: bool,
    pub quota: bool,
    pub model_scoped: bool,
}

/// Statuses after which another account or combo member is tried (Go `RetryableStatusCodes`).
pub const RETRYABLE_STATUS_CODES: &[u16] = &[401, 402, 403, 429, 502, 503, 504];

/// A combo's own trigger statuses; an empty, absent or unreadable override means the global list.
pub fn fallback_trigger_set(raw: &str) -> Vec<u16> {
    let Some(statuses) = serde_json::from_str::<Vec<u16>>(raw.trim())
        .ok()
        .filter(|items| !items.is_empty())
    else {
        return RETRYABLE_STATUS_CODES.to_vec();
    };
    statuses
}

/// Reports whether an upstream status is retryable for provider fallback.
pub fn is_retryable_status(status: u16) -> bool {
    RETRYABLE_STATUS_CODES.contains(&status)
}

/// Exponential retry cooldown, with level zero and one both at two seconds.
pub fn quota_cooldown(backoff_level: u32) -> u64 {
    BASE_BACKOFF_MS
        .saturating_mul(
            1u64.checked_shl(backoff_level.saturating_sub(1).min(63))
                .unwrap_or(u64::MAX),
        )
        .min(MAX_BACKOFF_MS)
}

/// Escalating account lockout: 24h, 48h, 96h, 168h, then 336h.
pub fn escalating_lockout_cooldown_ms(failure_streak: u32) -> u64 {
    match failure_streak {
        0 => 0,
        1 => 24 * 60 * 60 * 1000,
        2 => 48 * 60 * 60 * 1000,
        3 => 96 * 60 * 60 * 1000,
        4 => 168 * 60 * 60 * 1000,
        _ => 336 * 60 * 60 * 1000,
    }
}

const QUOTA_WORDS: &[&str] = &[
    "insufficient balance",
    "insufficient credit",
    "credits exhausted",
    "credit exhausted",
    "no remaining credits",
    "quota exceeded",
    "insufficient quota",
    "insufficient points",
    "insufficient_points",
    "monthly limit",
    "frequency limit",
    "payment required",
    "free allowance",
    "insufficient_quota",
    "billing_error",
    "exceeded your current quota",
    "credit balance is too low",
];
const BACKOFF_WORDS: &[&str] = &[
    "rate limit",
    "too many requests",
    "tokens per minute",
    "requests per minute",
    "capacity",
    "overloaded",
    "resource_exhausted",
    "resource has been exhausted",
    "model_capacity_exhausted",
    "server is temporarily unavailable",
];
const CREDIT_CODES: &[&str] = &[
    "insufficient_quota",
    "insufficient_user_quota",
    "insufficient_balance",
    "billing_hard_limit_reached",
    "credit_balance_too_low",
    "credit_balance_exhausted",
];

/// What a turn that ended without an answer, or a dropped connection, reads like in a 502/504.
const TRANSIENT_DROPS: &[&str] = &[
    "function_invocation_timeout",
    "an error occurred with your deployment",
    "deployment_",
    "fetch connect timeout",
    "stream_terminated",
    "other side closed",
    "socket hang up",
    "econnreset",
    "und_err_socket",
    "zero usable content",
    "returned an empty stream",
    "dropped before first output",
    "carried no completion chunk",
];

/// Busbar `markAccountUnavailable`: an empty turn or a transport drop says nothing about the
/// account or the model, so the next account is tried and nothing is parked.
pub fn is_transient_drop(status: u16, body: &[u8]) -> bool {
    if status == 499 {
        return true;
    }
    if !matches!(status, 502 | 504) {
        return false;
    }
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    TRANSIENT_DROPS.iter().any(|word| text.contains(word))
        || text
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|word| word == "terminated")
}

/// Classifies status and extracted message; provider codes stay provider-scoped.
pub fn classify_error(
    status: u16,
    message: &str,
    backoff_level: u32,
    body: Option<&[u8]>,
) -> ErrorClassification {
    classify_error_for_provider(status, message, backoff_level, "", body)
}

/// Classifies status, extracted message, provider id, and optional raw JSON envelope.
pub fn classify_error_for_provider(
    status: u16,
    message: &str,
    backoff_level: u32,
    provider: &str,
    body: Option<&[u8]>,
) -> ErrorClassification {
    let text = message.to_ascii_lowercase();
    let provider = crate::registry::resolve_alias(canonical_provider(provider));
    let has_credit_code = body.is_some_and(looks_like_credit_code)
        || CREDIT_CODES
            .iter()
            .any(|code| message.trim().eq_ignore_ascii_case(code));
    if status == 400 && has_credit_code {
        return ErrorClassification {
            should_fallback: true,
            cooldown_ms: QUOTA_EXHAUSTED_COOLDOWN_MS,
            new_backoff_level: backoff_level,
            model_scoped: false,
        };
    }
    let quota_on_400 = status != 400
        || has_credit_code
        || matches!(provider, "commandcode" | "bai")
        || ["openai-compatible-", "anthropic-compatible-", "custom-embedding-"]
            .iter()
            .any(|prefix| provider.starts_with(prefix));

    let provider_rule = match provider {
        "deepseek-web" if text.contains("refused this account") => Some((86_400_000, false, false)),
        "deepseek-web" if text.contains("refused this address") => Some((1_800_000, false, false)),
        "autoclaw" if text.contains("810000") => Some((QUOTA_EXHAUSTED_COOLDOWN_MS, false, false)),
        "antigravity" if text.contains("disabled in this account for violation") => {
            Some((86_400_000, false, false))
        }
        // A spent extra-usage balance is the account's, so the next Claude account is tried.
        "claude" if text.contains("out of extra usage") => return backoff_verdict(backoff_level),
        "nvidia" if text.contains("degraded") => Some((900_000, false, true)),
        "free-pi" if text.contains(crate::free_pi::CODE_RATE_LIMIT_EXCEEDED) => {
            Some((5_000, false, false))
        }
        "free-pi" if crate::free_pi::DAILY_QUOTA_CODES.iter().any(|w| text.contains(w)) => {
            Some((120_000, true, false))
        }
        "free-pi" if text.contains("free_pi_token_expired") => Some((3_600_000, false, false)),
        "codebuddy-intl" | "codebuddy-cn"
            if text.contains("11158")
                || text.contains("model_not_in_plan")
                || text.contains("当前账号类型暂不支持该模型")
                || text.contains("14018")
                || text.contains("额度已用尽") =>
        {
            Some((
                if text.contains("额度已用尽") {
                    QUOTA_EXHAUSTED_COOLDOWN_MS
                } else {
                    120_000
                },
                text.contains("额度已用尽"),
                false,
            ))
        }
        "codebuddy-intl" | "codebuddy-cn"
            if text.contains("11140")
                || text.contains("account has been restricted due to unusual activity")
                || text.contains("账号存在异常行为") =>
        {
            Some((1_800_000, false, false))
        }
        "codebuddy-intl"
            if text.contains("request illegal") || text.contains("conversation id missing") =>
        {
            return backoff_verdict(backoff_level);
        }
        _ => None,
    };
    if let Some((cooldown, quota, model_scoped)) = provider_rule
        && (!quota || quota_on_400)
    {
        return ErrorClassification {
            should_fallback: true,
            cooldown_ms: cooldown,
            new_backoff_level: backoff_level,
            model_scoped,
        };
    }

    // Google words a per-minute limit as "Quota exceeded ... requests_per_minute": it clears within
    // the minute, so it backs off like any other throttle.
    let short_window = status == 429
        && ["per minute", "per_minute", "per-minute", "per second", "per_second", "per-second"]
            .iter()
            .any(|window| text.contains(window));
    for word in QUOTA_WORDS {
        if short_window && matches!(*word, "quota exceeded" | "exceeded your current quota") {
            continue;
        }
        if text.contains(word) && quota_on_400 {
            return ErrorClassification {
                should_fallback: true,
                cooldown_ms: if *word == "insufficient_quota" || *word == "billing_error" {
                    120_000
                } else {
                    QUOTA_EXHAUSTED_COOLDOWN_MS
                },
                new_backoff_level: backoff_level,
                model_scoped: false,
            };
        }
    }
    if text.contains("no credentials") {
        return fixed_verdict(120_000, backoff_level);
    }
    if text.contains("request not allowed") {
        return fixed_verdict(5_000, backoff_level);
    }
    // Groq's per-minute token limit is a 413 carrying only this code. A 400 naming it stays the
    // request's own fault (a pinned Go rule).
    if status != 400 && text.contains("rate_limit_exceeded") {
        return backoff_verdict(backoff_level);
    }
    for word in BACKOFF_WORDS {
        if text.contains(word) {
            return backoff_verdict(backoff_level);
        }
    }
    let cooldown = match status {
        401..=404 => Some(120_000),
        429 | 502..=504 => return backoff_verdict(backoff_level),
        _ => None,
    };
    if let Some(ms) = cooldown {
        return fixed_verdict(ms, backoff_level);
    }
    if (400..500).contains(&status) && !matches!(status, 401 | 402 | 403 | 429) {
        return ErrorClassification::default();
    }
    ErrorClassification {
        should_fallback: true,
        cooldown_ms: TRANSIENT_COOLDOWN_MS,
        new_backoff_level: backoff_level,
        model_scoped: false,
    }
}

fn canonical_provider(provider: &str) -> &str {
    match provider {
        "cbai" => "codebuddy-intl",
        "cd" | "cbcn" => "codebuddy-cn",
        "fp" | "freepi" => "free-pi",
        "nv" => "nvidia",
        "ag" => "antigravity",
        "ds-web" => "deepseek-web",
        other => other,
    }
}
fn fixed_verdict(cooldown_ms: u64, level: u32) -> ErrorClassification {
    ErrorClassification {
        should_fallback: true,
        cooldown_ms,
        new_backoff_level: level,
        model_scoped: false,
    }
}
fn backoff_verdict(level: u32) -> ErrorClassification {
    let next = level.saturating_add(1).min(MAX_BACKOFF_LEVEL);
    ErrorClassification {
        should_fallback: true,
        cooldown_ms: quota_cooldown(next),
        new_backoff_level: next,
        model_scoped: false,
    }
}

/// Detects known structured credit codes in an upstream JSON error envelope.
pub fn looks_like_credit_code(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let code = value
        .get("error")
        .and_then(|e| e.get("code"))
        .or_else(|| value.get("code"));
    code.and_then(serde_json::Value::as_str).is_some_and(|s| {
        CREDIT_CODES
            .iter()
            .any(|known| s.trim().eq_ignore_ascii_case(known))
    })
}

const QUOTA_DETECT: &[&str] = &[
    "monthly limit",
    "monthly quota",
    "per month limit",
    "per-month limit",
    "quota exceeded",
    "exceeded quota",
    "exceed quota",
    "exceeded your current quota",
    "insufficient quota",
    "insufficient balance",
    "insufficient credit",
    "billing cap",
    "credit exhausted",
    "credits exhausted",
    "out of credits",
    "no remaining credit",
    "hard limit",
    "plan limit",
    "resource exhausted",
    "individual quota reached",
    "enable overages",
    "billing required",
    "payment required",
    "balance=0",
    "frequency limit",
];
const RATE_DETECT: &[&str] = &[
    "rate limit",
    "rate_limit",
    "ratelimit",
    "too many requests",
    "resource_exhausted",
    "resource has been exhausted",
    "requests per minute",
    "rpm limit",
    "tpm limit",
    "tokens per minute",
    "requests per day",
    "rpd limit",
    "429",
];
const PERMANENT_DETECT: &[&str] = &[
    "invalid api key",
    "invalid_api_key",
    "invalid key",
    "apikey is invalid",
    "incorrect api key",
    "unauthorized",
    "authentication_error",
    "authentication failed",
    "permission denied",
    "access denied",
    "not authorized",
    "invalid_grant",
    "invalid_token",
    "token expired",
    "token has expired",
    "revoked",
    "no credentials",
    "account suspended",
    "account disabled",
    "not found",
    "this service has been disabled in this account",
    "tos_violation",
];
const THROTTLE_WINDOW: &[&str] = &[
    "per minute",
    "per-minute",
    "per second",
    "per-second",
    "per hour",
    "requests per minute",
    "requests per second",
    "tokens per minute",
    "tokens per second",
    "rpm limit",
    "tpm limit",
    "rps limit",
    "too many requests",
];

/// Reports exhausted quota/credit wording.
pub fn looks_like_quota_exhausted(text: &str) -> bool {
    contains_any(text, QUOTA_DETECT)
}
/// Reports permanent credential/account failures.
pub fn looks_like_permanent_failure(text: &str) -> bool {
    contains_any(text, PERMANENT_DETECT)
}
/// Reports explicit short-window throttling.
pub fn looks_like_throttle_window(text: &str) -> bool {
    contains_any(text, THROTTLE_WINDOW)
}
/// Reports rate-limit wording.
pub fn looks_like_rate_limited(text: &str) -> bool {
    contains_any(text, RATE_DETECT)
}
fn contains_any(text: &str, words: &[&str]) -> bool {
    let lower = text.to_ascii_lowercase();
    words.iter().any(|w| lower.contains(w))
}

/// Model-fit diagnostic patterns and accepted upstream statuses.
pub const MODEL_FIT_ERROR_PATTERNS: &[&str] = &[
    "context_length_exceeded",
    "maximum context length",
    "prompt is too long",
    "reduce the length of the messages",
    "input is too long",
    "too many tokens",
    "context window",
    "exceeds the maximum number of tokens",
    r#"unsupported value \"image"#,
    r#"unsupported value "image"#,
    "not support image",
    "image input not supported",
    "images are not supported",
];
/// Detects request-too-large/model-modality errors at accepted statuses.
pub fn is_model_fit_error(status: u16, body: &[u8]) -> bool {
    if !matches!(status, 400 | 403 | 413 | 422) {
        return false;
    }
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    MODEL_FIT_ERROR_PATTERNS.iter().any(|p| text.contains(p))
}

/// One decoded AWS EventStream frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventStreamFrame {
    pub headers: std::collections::BTreeMap<String, String>,
    pub payload: Vec<u8>,
}

/// EventStream frame decoding failures.
#[derive(Debug, thiserror::Error)]
pub enum EventStreamError {
    #[error("aws eventstream ended mid-frame")]
    Truncated,
    #[error("invalid eventstream frame: {0}")]
    Invalid(String),
    #[error("eventstream I/O: {0}")]
    Io(#[from] io::Error),
}

/// Stateful reader over AWS EventStream bytes.
pub struct EventStreamReader<R> {
    reader: R,
}
impl<R: Read> EventStreamReader<R> {
    /// Creates reader for a byte stream.
    pub fn new(reader: R) -> Self {
        Self { reader }
    }
    /// Reads next frame; returns `Ok(None)` only at clean frame boundary.
    pub fn read_frame(&mut self) -> Result<Option<EventStreamFrame>, EventStreamError> {
        let mut prelude = [0u8; 12];
        let mut got = 0;
        while got < prelude.len() {
            match self.reader.read(&mut prelude[got..]) {
                Ok(0) if got == 0 => return Ok(None),
                Ok(0) => return Err(EventStreamError::Truncated),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(EventStreamError::Io(e)),
            }
        }
        let total = u32::from_be_bytes(
            prelude[0..4]
                .try_into()
                .map_err(|_| EventStreamError::Invalid("bad total length".into()))?,
        ) as usize;
        let headers_len = u32::from_be_bytes(
            prelude[4..8]
                .try_into()
                .map_err(|_| EventStreamError::Invalid("bad header length".into()))?,
        ) as usize;
        if !(MIN_FRAME..=MAX_EVENTSTREAM_MESSAGE_BYTES).contains(&total) {
            return Err(EventStreamError::Invalid(format!(
                "frame length {total} outside bounds"
            )));
        }
        if headers_len > MAX_EVENTSTREAM_HEADERS_BYTES || headers_len > total - MIN_FRAME {
            return Err(EventStreamError::Invalid(format!(
                "header length {headers_len} exceeds frame"
            )));
        }
        if u32::from_be_bytes(
            prelude[8..12]
                .try_into()
                .map_err(|_| EventStreamError::Invalid("bad prelude crc".into()))?,
        ) != crc32(&prelude[..8])
        {
            return Err(EventStreamError::Invalid("prelude CRC mismatch".into()));
        }
        let mut frame = vec![0; total];
        frame[..12].copy_from_slice(&prelude);
        self.reader.read_exact(&mut frame[12..]).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                EventStreamError::Truncated
            } else {
                EventStreamError::Io(e)
            }
        })?;
        let crc_at = total - 4;
        let expected = u32::from_be_bytes(
            frame[crc_at..]
                .try_into()
                .map_err(|_| EventStreamError::Invalid("bad message crc".into()))?,
        );
        if expected != crc32(&frame[..crc_at]) {
            return Err(EventStreamError::Invalid("message CRC mismatch".into()));
        }
        let header_end = 12 + headers_len;
        let mut offset = 12;
        let mut headers = std::collections::BTreeMap::new();
        while offset < header_end {
            let name_len = *frame
                .get(offset)
                .filter(|_| offset < header_end)
                .ok_or_else(|| EventStreamError::Invalid("header exceeds declared bounds".into()))?
                as usize;
            offset += 1;
            if offset + name_len + 1 > header_end {
                return Err(EventStreamError::Invalid(
                    "header exceeds its declared bounds".into(),
                ));
            }
            let name = String::from_utf8_lossy(&frame[offset..offset + name_len]).into_owned();
            offset += name_len;
            if headers.contains_key(&name) {
                return Err(EventStreamError::Invalid(format!(
                    "duplicate header {name:?}"
                )));
            }
            let kind = frame[offset];
            offset += 1;
            let (value, consumed) = decode_header_value(&frame, offset, header_end, kind)?;
            offset += consumed;
            headers.insert(name, value);
        }
        Ok(Some(EventStreamFrame {
            headers,
            payload: frame[header_end..crc_at].to_vec(),
        }))
    }
}

fn decode_header_value(
    frame: &[u8],
    offset: usize,
    end: usize,
    kind: u8,
) -> Result<(String, usize), EventStreamError> {
    let bad =
        || EventStreamError::Invalid(format!("header value type {kind} exceeds header bounds"));
    let bytes = |count: usize| {
        frame
            .get(offset..offset + count)
            .filter(|_| offset + count <= end)
            .ok_or_else(bad)
    };
    let value = match kind {
        0 => return Ok(("true".into(), 0)),
        1 => return Ok(("false".into(), 0)),
        2 => i8::from_be_bytes([*bytes(1)?.first().ok_or_else(bad)?]).to_string(),
        3 => i16::from_be_bytes(bytes(2)?.try_into().map_err(|_| bad())?).to_string(),
        4 => i32::from_be_bytes(bytes(4)?.try_into().map_err(|_| bad())?).to_string(),
        5 | 8 => i64::from_be_bytes(bytes(8)?.try_into().map_err(|_| bad())?).to_string(),
        6 | 7 => {
            let len = u16::from_be_bytes(bytes(2)?.try_into().map_err(|_| bad())?) as usize;
            let text = String::from_utf8_lossy(bytes(2 + len)?[2..].into()).into_owned();
            return Ok((text, 2 + len));
        }
        9 => {
            let raw = bytes(16)?;
            let mut out = String::with_capacity(36);
            for (i, b) in raw.iter().enumerate() {
                if matches!(i, 4 | 6 | 8 | 10) {
                    out.push('-');
                }
                out.push_str(&format!("{b:02x}"));
            }
            return Ok((out, 16));
        }
        _ => {
            return Err(EventStreamError::Invalid(format!(
                "unknown header value type {kind}"
            )));
        }
    };
    let consumed = match kind {
        2 => 1,
        3 => 2,
        4 => 4,
        _ => 8,
    };
    Ok((value, consumed))
}

/// Decodes CRC-32/IEEE used by AWS EventStream.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn retry_backoff_and_status_scope_match_upstream() {
        assert_eq!(quota_cooldown(0), 2_000);
        assert_eq!(quota_cooldown(3), 8_000);
        assert_eq!(
            classify_error(400, "bad request", 0, None),
            ErrorClassification::default()
        );
        assert_eq!(
            classify_error(429, "too many requests", 0, None).new_backoff_level,
            1
        );
        assert_eq!(
            classify_error_for_provider(403, "refused this account", 0, "deepseek-web", None)
                .cooldown_ms,
            86_400_000
        );
        assert!(looks_like_permanent_failure("tos_violation"));
        assert!(is_model_fit_error(403, b"context window is exceeded"));
    }

    #[test]
    fn frame_header_and_truncation_are_checked() {
        let mut frame = vec![0; 16];
        frame[0..4].copy_from_slice(&16u32.to_be_bytes());
        let prelude_crc = crc32(&frame[..8]);
        frame[8..12].copy_from_slice(&prelude_crc.to_be_bytes());
        let message_crc = crc32(&frame[..12]);
        frame[12..16].copy_from_slice(&message_crc.to_be_bytes());
        let parsed = EventStreamReader::new(Cursor::new(frame.clone()))
            .read_frame()
            .expect("valid frame")
            .expect("frame exists");
        assert!(parsed.payload.is_empty());
        assert!(matches!(
            EventStreamReader::new(Cursor::new(frame[..14].to_vec())).read_frame(),
            Err(EventStreamError::Truncated)
        ));
        frame[15] ^= 1;
        assert!(matches!(
            EventStreamReader::new(Cursor::new(frame)).read_frame(),
            Err(EventStreamError::Invalid(_))
        ));
    }
}
