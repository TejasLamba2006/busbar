//! Account-level enforcement: the way this site says "not this account, not now".
//!
//! Everything arrives as HTTP 200 with the refusal in the payload, so a reader that trusts the
//! status reads a muted account as a cut-off session and the router keeps sending turns to it,
//! which is how an account that was briefly muted earns a longer mute. A mute and a burst limit
//! must reach the router as 429 (cool the account down, rotate), never as a retried 502.

use serde_json::{Value, json};
use std::time::Duration;

pub const CODE_AUTH_FAILED: i64 = 40003;
/// MISSING_TOKEN in the site's bundle. It is not a rate limit: a request that carried no
/// credential is a credential problem, not something to cool down and retry.
pub const CODE_MISSING_TOKEN: i64 = 40002;
pub const CODE_REQUEST_ENCRYPTED: i64 = 40006;
pub const CODE_USER_BANNED: i64 = 40012;
pub const CODE_IP_RESTRICTED: i64 = 40029;
pub const CODE_MUTED: i64 = 50006;
const MUTE_BIZ_CODE: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Muted,
    Banned,
    IpRestricted,
    RateLimited,
    /// Client-version/capability refusal: not the account's fault, so no cooldown, but no answer.
    ClientRejected,
    Enforced,
}

#[derive(Debug, Clone)]
pub struct Enforcement {
    pub kind: Kind,
    pub message: String,
    /// How long the upstream said the account is out for; zero when it named no end.
    pub retry_after: Duration,
}

impl Enforcement {
    fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: Duration::ZERO,
        }
    }

    /// The status the router acts on. A ban is 403: cooling it down would only send the next turn
    /// to the same refusal. A client refusal is the gateway's own problem and not a reason to
    /// punish an account.
    pub fn status(&self) -> u16 {
        match self.kind {
            Kind::Muted | Kind::RateLimited => 429,
            Kind::Banned | Kind::IpRestricted => 403,
            _ => 502,
        }
    }

    fn message_with_wait(&self) -> String {
        let mut message = format!("deepseek-web: {}", self.message);
        if !self.retry_after.is_zero() {
            message.push_str(&format!(
                " (available again after {})",
                format_duration(self.retry_after)
            ));
        }
        message
    }

    /// The error document the router sees; the wait travels as `Retry-After`, where the cooldown
    /// path reads it from.
    pub fn error_body(&self) -> Value {
        json!({"error": {
            "message": self.message_with_wait(),
            "type": "upstream_error",
            "code": self.status(),
        }})
    }

    pub fn retry_after_header(&self) -> Option<String> {
        (!self.retry_after.is_zero()).then(|| self.retry_after.as_secs_f64().round().to_string())
    }
}

/// Go's `Duration.String()` for whole seconds: `72h0m0s`, `45s`.
fn format_duration(duration: Duration) -> String {
    let total = duration.as_secs_f64().round() as u64;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m{seconds}s"),
        _ => format!("{hours}h{minutes}m{seconds}s"),
    }
}

/// Reads a refusal out of a non-streamed 200 body: the mute envelope, or the site's general
/// application error (`{"code":<int>,"msg":"…"}`).
pub fn from_body(body: &[u8]) -> Option<Enforcement> {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let envelope: Value = serde_json::from_str(trimmed).ok()?;
    if !envelope.is_object() {
        return None;
    }
    let data = envelope.get("data");
    let int = |value: Option<&Value>| value.and_then(Value::as_i64).unwrap_or(0);
    let biz_code = int(data.and_then(|data| data.get("biz_code")));
    let biz_msg = data
        .and_then(|data| data.get("biz_msg"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let biz_data = data.and_then(|data| data.get("biz_data"));
    let is_muted = int(biz_data.and_then(|data| data.get("is_muted")));
    let mute_until = biz_data
        .and_then(|data| data.get("mute_until"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if let Some(muted) = mute_from_envelope(biz_code, biz_msg, is_muted, mute_until) {
        return Some(muted);
    }
    let code = int(envelope.get("code"));
    if code != 0 {
        return for_code(
            code,
            envelope
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
    }
    None
}

/// Maps one application error code onto the refusal the router acts on. The codes come from the
/// site's own bundle, not from inference.
pub fn for_code(code: i64, message: &str) -> Option<Enforcement> {
    Some(match code {
        // Not an enforcement: a dead or absent credential is an auth failure the caller maps to 401.
        CODE_AUTH_FAILED | CODE_MISSING_TOKEN => return None,
        CODE_REQUEST_ENCRYPTED => Enforcement::new(
            Kind::Enforced,
            format!("the upstream refused the request body: {message}"),
        ),
        CODE_USER_BANNED => Enforcement::new(
            Kind::Banned,
            format!("the upstream refused this account: {message}"),
        ),
        CODE_IP_RESTRICTED => Enforcement::new(
            Kind::IpRestricted,
            format!("the upstream refused this address: {message}"),
        ),
        CODE_MUTED => Enforcement::new(
            Kind::Muted,
            format!("the upstream muted this account: {message}"),
        ),
        _ => Enforcement::new(
            Kind::Enforced,
            format!("upstream refused the turn (code {code}): {message}"),
        ),
    })
}

/// Either carrier is enough: `biz_code: 5` is the observed code, and a `biz_msg` that says
/// "muted" is the same refusal spelled differently.
pub fn mute_from_envelope(
    biz_code: i64,
    biz_msg: &str,
    is_muted: i64,
    mute_until: f64,
) -> Option<Enforcement> {
    let muted =
        biz_code == MUTE_BIZ_CODE || is_muted == 1 || biz_msg.to_lowercase().contains("mute");
    if !muted {
        return None;
    }
    let message = if biz_msg.is_empty() {
        "account is muted by the upstream"
    } else {
        biz_msg
    };
    let mut enforcement = Enforcement::new(Kind::Muted, message);
    if mute_until > 0.0 {
        let until = mute_until as i64;
        let now = chrono::Utc::now().timestamp();
        if until > now {
            enforcement.retry_after = Duration::from_secs((until - now) as u64);
            let stamp = chrono::DateTime::from_timestamp(until, 0)
                .map(|time| time.format("%Y-%m-%dT%H:%M:%SZ").to_string())
                .unwrap_or_default();
            enforcement.message = format!("{message} until {stamp}");
        }
    } else {
        // A mute with no announced end is still not a turn to retry.
        enforcement.message = format!("{message} (no release time given)");
    }
    Some(enforcement)
}

/// Reads a refusal out of one stream event payload: a top-level `type: "error"` object,
/// sometimes wrapped as `{"v":{…}}`.
pub fn from_event(payload: &[u8]) -> Option<Enforcement> {
    let event: Value = serde_json::from_slice(payload).ok()?;
    let read = |value: &Value| {
        (
            value
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            value
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            value
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            value
                .get("finish_reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        )
    };
    let (mut kind, mut content, mut msg, mut finish) = read(&event);
    if !kind.eq_ignore_ascii_case("error")
        && let Some(wrapped) = event.get("v").filter(|wrapped| wrapped.is_object())
    {
        (kind, content, msg, finish) = read(wrapped);
    }
    if !kind.eq_ignore_ascii_case("error") {
        return None;
    }
    let message = if !content.is_empty() {
        content
    } else if !msg.is_empty() {
        msg
    } else {
        "upstream refused the turn".to_owned()
    };
    let class = if finish.contains("rate_limit") || message.to_lowercase().contains("频繁") {
        Kind::RateLimited
    } else if finish.contains("unsupported_client") {
        Kind::ClientRejected
    } else {
        Kind::Enforced
    };
    Some(Enforcement::new(class, format!("{message} ({finish})")))
}
