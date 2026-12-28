//! Stored-payload PII redaction: the opt-in log-path sanitizer.
//!
//! Applied to the gateway's own stored payloads rather than to a response on the
//! wire. Off by default; switched on with `PII_RESPONSE_SANITIZATION=true`. The
//! `pii` detector group is a different thing (a live-traffic policy the operator
//! configures per target) and stays as it is.

use super::detectors::{
    AWS_ACCESS_KEY_RE, CARD_RE, EMAIL_RE, IBAN_RE, IPV4_RE, NIK_RE, luhn, valid_iban,
};
use super::rx::builtin;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// Switches stored-payload PII redaction on.
pub const ENV_PII_REDACTION: &str = "PII_RESPONSE_SANITIZATION";
/// Picks what a detection does: `redact` (default), `warn` (report only) or `off`.
pub const ENV_PII_MODE: &str = "PII_RESPONSE_SANITIZATION_MODE";

/// What a detection does to a stored payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiiMode {
    Redact,
    Warn,
    Off,
}

/// Parse the mode setting. `block` is a response-path action with no meaning for
/// a stored row, so it behaves as redact here.
pub fn parse_mode(raw: &str) -> PiiMode {
    match raw.trim().to_lowercase().as_str() {
        "off" | "false" => PiiMode::Off,
        "warn" => PiiMode::Warn,
        _ => PiiMode::Redact,
    }
}

/// Whether the pass runs at all for these raw env values.
pub fn parse_enabled(flag: &str, mode: &str) -> bool {
    if parse_mode(mode) == PiiMode::Off {
        return false;
    }
    matches!(
        flag.trim().to_lowercase().as_str(),
        "1" | "t" | "true" | "yes" | "on"
    )
}

/// The configured mode (`redact`, `warn` or `off`).
pub fn stored_pii_mode() -> PiiMode {
    parse_mode(&std::env::var(ENV_PII_MODE).unwrap_or_default())
}

/// Whether the stored-payload pass runs at all.
pub fn stored_pii_redaction_enabled() -> bool {
    parse_enabled(
        &std::env::var(ENV_PII_REDACTION).unwrap_or_default(),
        &std::env::var(ENV_PII_MODE).unwrap_or_default(),
    )
}

struct Class {
    name: &'static str,
    re: Regex,
    marker: &'static str,
    ipv6: bool,
    validate: Option<fn(&str) -> bool>,
}

fn class(name: &'static str, re: &Regex, marker: &'static str) -> Class {
    Class {
        name,
        re: re.clone(),
        marker,
        ipv6: false,
        validate: None,
    }
}

static CLASSES: LazyLock<Vec<Class>> = LazyLock::new(|| {
    let mut luhn_card = class("credit_card", &CARD_RE, "[CC_REDACTED]");
    luhn_card.validate = Some(luhn);
    let mut iban = class("iban", &IBAN_RE, "[IBAN_REDACTED]");
    iban.validate = Some(valid_iban);
    let mut nik = class("id_nik", &NIK_RE, "[ID_NIK_REDACTED]");
    nik.validate = Some(luhn);
    let mut ipv6 = class("ipv6_address", &IPV6_RE, "[IP_REDACTED]");
    ipv6.ipv6 = true;
    vec![
        class("email", &EMAIL_RE, "[EMAIL_REDACTED]"),
        class("ssn", &builtin(r"\b\d{3}-\d{2}-\d{4}\b"), "[SSN_REDACTED]"),
        luhn_card,
        iban,
        nik,
        class(
            "phone_us",
            &builtin(r"\b(?:\+?1[-. ]?)?\(?\d{3}\)?[-. ]?\d{3}[-. ]?\d{4}\b"),
            "[PHONE_REDACTED]",
        ),
        class(
            "phone_br",
            &builtin(r"\b(?:\+?55[-. ]?)?\(?\d{2}\)?[-. ]?(?:9\d{4}|[2-5]\d{3})[-. ]?\d{4}\b"),
            "[PHONE_REDACTED]",
        ),
        class(
            "cpf",
            &builtin(r"\b\d{3}\.?\d{3}\.?\d{3}-?\d{2}\b"),
            "[CPF_REDACTED]",
        ),
        class(
            "cnpj",
            &builtin(r"\b\d{2}\.?\d{3}\.?\d{3}/?\d{4}-?\d{2}\b"),
            "[CNPJ_REDACTED]",
        ),
        // Every dotted quad, not only the routable ones: this is a stored copy,
        // and a private address in a log line is still an address.
        class("ip_address", &IPV4_RE, "[IP_REDACTED]"),
        ipv6,
        class("aws_key", &AWS_ACCESS_KEY_RE, "[AWS_KEY_REDACTED]"),
        // A key-shaped token the credential detectors do not name by prefix.
        class(
            "api_key_generic",
            &builtin(r"\b(?:sk|pk|api|key|token)[_-][a-zA-Z0-9]{20,}\b"),
            "[API_KEY_REDACTED]",
        ),
    ]
});

/// The reference's IPv6 alternation. The bare `::` alternative is deliberately
/// absent: it is load-bearing syntax in Python (`s[::-1]`), Rust (`::std`), C++
/// (`std::`) and Markdown (`:::note`), so matching it would rewrite code.
static IPV6_RE: LazyLock<Regex> = LazyLock::new(|| {
    builtin(
        r"(?:[0-9a-fA-F]{1,4}(?::[0-9a-fA-F]{1,4}){7}|(?:[0-9a-fA-F]{1,4}:){1,7}:|::(?:[0-9a-fA-F]{1,4}:){0,6}[0-9a-fA-F]{1,4}|[0-9a-fA-F]{1,4}::(?:[0-9a-fA-F]{1,4}:){0,5}[0-9a-fA-F]{1,4}|(?:[0-9a-fA-F]{1,4}:){2,}:(?:[0-9a-fA-F]{1,4}:){0,4}[0-9a-fA-F]{1,4}|(?:[0-9a-fA-F]{1,4}:){3,}:(?:[0-9a-fA-F]{1,4}:){0,3}[0-9a-fA-F]{1,4}|(?:[0-9a-fA-F]{1,4}:){4,}:(?:[0-9a-fA-F]{1,4}:){0,2}[0-9a-fA-F]{1,4}|(?:[0-9a-fA-F]{1,4}:){5,}:(?:[0-9a-fA-F]{1,4}:){0,1}[0-9a-fA-F]{1,4}|(?:[0-9a-fA-F]{1,4}:){6,}:[0-9a-fA-F]{1,4})",
    )
});

/// Invisible formatting characters stripped before scanning: an address written
/// as "bil\u{200b}ling@acme.com" matches no pattern until they are removed.
const ZERO_WIDTH: [char; 7] = [
    '\u{200b}', '\u{200c}', '\u{200d}', '\u{200e}', '\u{200f}', '\u{2060}', '\u{feff}',
];

/// Walk a decoded payload and replace every detected value with its class
/// marker, in place. Returns whether anything was replaced and the class names
/// found (what a warn-mode caller logs). Does nothing unless the env switches
/// the pass on.
pub fn redact_stored_pii(v: &mut Value) -> (bool, Vec<String>) {
    if !stored_pii_redaction_enabled() {
        return (false, Vec::new());
    }
    redact_stored_pii_with(v, stored_pii_mode())
}

/// [`redact_stored_pii`] with the mode given explicitly (the pass is assumed on).
pub fn redact_stored_pii_with(v: &mut Value, mode: PiiMode) -> (bool, Vec<String>) {
    let mut classes = Vec::new();
    let changed = redact_value(v, mode == PiiMode::Warn, &mut classes);
    (changed, classes)
}

fn redact_value(v: &mut Value, warn: bool, classes: &mut Vec<String>) -> bool {
    match v {
        Value::String(s) => match redact_string(s, warn, classes) {
            Some(out) => {
                *s = out;
                true
            }
            None => false,
        },
        // Every member must be visited: `any` would stop redacting after the first hit.
        Value::Object(m) => m
            .values_mut()
            .map(|x| redact_value(x, warn, classes))
            .collect::<Vec<_>>()
            .contains(&true),
        Value::Array(a) => a
            .iter_mut()
            .map(|x| redact_value(x, warn, classes))
            .collect::<Vec<_>>()
            .contains(&true),
        _ => false,
    }
}

fn redact_string(s: &str, warn: bool, classes: &mut Vec<String>) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    let cleaned = strip_zero_width(s);
    let spans = detect_spans(&cleaned);
    if spans.is_empty() {
        return None;
    }
    for sp in &spans {
        if !classes.iter().any(|c| c == sp.class) {
            classes.push(sp.class.to_owned());
        }
    }
    if warn {
        return None;
    }
    let mut out = String::with_capacity(cleaned.len());
    let mut cursor = 0;
    for sp in &spans {
        out.push_str(&cleaned[cursor..sp.start]);
        out.push_str(sp.marker);
        cursor = sp.end;
    }
    out.push_str(&cleaned[cursor..]);
    Some(out)
}

struct Span {
    start: usize,
    end: usize,
    class: &'static str,
    marker: &'static str,
}

fn detect_spans(text: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for c in CLASSES.iter() {
        for m in c.re.find_iter(text) {
            if m.start() == m.end() {
                continue;
            }
            // A value class that admits a trailing separator can swallow the
            // space that follows it; a separator at the end of a match is never
            // part of the value.
            let trimmed = m.as_str().trim_end_matches([' ', '-']);
            if trimmed.is_empty() {
                continue;
            }
            let (start, end) = (m.start(), m.start() + trimmed.len());
            if !accepts(c.ipv6, text.as_bytes(), start, end) {
                continue;
            }
            if c.validate.is_some_and(|f| !f(&text[start..end])) {
                continue;
            }
            out.push(Span {
                start,
                end,
                class: c.name,
                marker: c.marker,
            });
        }
    }
    if out.len() < 2 {
        return out;
    }
    // Longest match at a position wins and no span is rewritten twice.
    out.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    let mut kept: Vec<Span> = Vec::with_capacity(out.len());
    for sp in out {
        if kept.last().is_some_and(|k| sp.start < k.end) {
            continue;
        }
        kept.push(sp);
    }
    kept
}

/// Whether a match sits on a real value boundary rather than inside a longer
/// token: a neighbouring letter or digit means it is a fragment.
fn accepts(ipv6: bool, text: &[u8], start: usize, end: usize) -> bool {
    if start > 0 && text[start - 1].is_ascii_alphanumeric() {
        return false;
    }
    if end < text.len() && text[end].is_ascii_alphanumeric() {
        return false;
    }
    if !ipv6 {
        return true;
    }
    // A colon on either side means the match is a fragment of a longer
    // colon-separated form, which the wider alternation already covers.
    if start > 0 && text[start - 1] == b':' {
        return false;
    }
    if end < text.len() && text[end] == b':' {
        return false;
    }
    // A preceding "[" is admitted only when the bracket is not itself attached to
    // an alphanumeric byte: a URL literal ([::1]:8080) is an address, a subscript
    // (s[::1]) is code.
    !(start >= 2 && text[start - 1] == b'[' && text[start - 2].is_ascii_alphanumeric())
}

fn strip_zero_width(s: &str) -> String {
    if !s.contains(ZERO_WIDTH) {
        return s.to_owned();
    }
    s.chars().filter(|c| !ZERO_WIDTH.contains(c)).collect()
}
