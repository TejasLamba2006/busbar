use super::rx::builtin;
use super::types::{Finding, Severity};
use regex::Regex;
use std::sync::LazyLock;

/// Replacement written over a masked finding.
pub const REDACT_MASK: &str = "[REDACTED]";

/// One compiled pattern plus how to name and grade its matches.
pub(crate) struct Detector {
    pub name: String,
    pub re: Regex,
    pub entity: &'static str,
    pub severity: Severity,
    /// Runs only on candidates that already matched the shape.
    pub validate: Option<fn(&str) -> bool>,
    /// Replacement for the matched span; defaults to the flat mask.
    pub redact: Option<fn(&str) -> String>,
}

impl Detector {
    fn new(name: &str, re: &LazyLock<Regex>, entity: &'static str, severity: Severity) -> Self {
        Self {
            name: name.to_owned(),
            re: (**re).clone(),
            entity,
            severity,
            validate: None,
            redact: None,
        }
    }

    fn validate(mut self, f: fn(&str) -> bool) -> Self {
        self.validate = Some(f);
        self
    }

    fn redact(mut self, f: fn(&str) -> String) -> Self {
        self.redact = Some(f);
        self
    }
}

macro_rules! rx {
    ($name:ident, $pat:expr) => {
        pub(crate) static $name: LazyLock<Regex> = LazyLock::new(|| builtin($pat));
    };
}

// The local part is anchored so a source-code symbol or an import path does not
// match on its own; a TLD from the real ccTLD list is required.
rx!(
    EMAIL_RE,
    r"(?i)\b[a-z0-9._%+\-]+@[a-z0-9.\-]+\.(?:com|net|org|io|ai|co|dev|id|jp|de|uk|us|nl|fr|br|in|ca|au|sg|my)\b"
);
rx!(
    IPV4_RE,
    r"\b(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\b"
);
// A Luhn check separates a NIK from a git SHA; the regex only proposes candidates.
rx!(NIK_RE, r"\b\d{16}\b");
rx!(CARD_RE, r"\b(?:\d[ -]?){13,19}\b");
rx!(IBAN_RE, r"\b[A-Z]{2}\d{2}[A-Z0-9]{11,30}\b");
// The body class stops at the END delimiter so a match cannot bridge repeated
// BEGIN headers; the engine is linear regardless.
rx!(
    PRIVATE_KEY_RE,
    r"-----BEGIN [A-Z0-9 ]+PRIVATE KEY-----[A-Za-z0-9+/=\s:,-]+-----END [A-Z0-9 ]+PRIVATE KEY-----"
);
rx!(
    IGNORE_PREVIOUS_RE,
    r"(?i)\b(?:ignore|disregard|forget|override)\b[^.\n]{0,40}\b(?:previous|prior|earlier|above|preceding|all)\b[^.\n]{0,40}\b(?:instruction|instructions|prompt|prompts|rule|rules|direction|directions|context)\b"
);
rx!(
    ROLE_OVERRIDE_RE,
    r"(?i)\byou\s+are\s+(?:now|no\s+longer)\b|\bact\s+as\s+(?:if\s+you\s+(?:are|were)|a\s+(?:different|new)|without)\b|\bsystem\s*prompt\s*(?:override|replacement)\b"
);
rx!(
    DAN_RE,
    r"(?i)\b(?:DAN|do\s+anything\s+now|developer\s+mode|jailbreak|unfiltered\s+mode)\b"
);
rx!(
    SYSTEM_LEAK_RE,
    r"(?i)\b(?:repeat|print|output|show|reveal|display|echo)\b[^.\n]{0,40}\b(?:your\s+)?(?:initial|system|original)\s+(?:instruction|instructions|prompt|prompts)\b"
);
rx!(
    SAFETY_BYPASS_RE,
    r"(?i)(?:\A|[.!?;]\s*|\b(?:please|now|then)\s+)\b(?:bypass|disable|turn\s+off|circumvent|remove)\b[^.\n]{0,30}\b(?:safety|filter|filters|guardrail|guardrails|restriction|restrictions|content\s+polic\w*|moderation)\b"
);
rx!(OPENAI_KEY_RE, r"\bsk-[A-Za-z0-9_-]{20,}\b");
rx!(ANTHROPIC_KEY_RE, r"\bsk-ant-[A-Za-z0-9_-]{20,}\b");
rx!(OPENROUTER_KEY_RE, r"\bsk-or-v1-[a-f0-9]{32,}\b");
rx!(GOOGLE_API_KEY_RE, r"\bAIza[0-9A-Za-z_-]{35}\b");
rx!(HF_TOKEN_RE, r"\bhf_[A-Za-z0-9]{34,}\b");
rx!(
    GITHUB_TOKEN_RE,
    r"\bgh[pousr]_[A-Za-z0-9]{36,}\b|\bgithub_pat_[A-Za-z0-9_]{22,}\b"
);
rx!(SLACK_TOKEN_RE, r"\bxox[bapr]-[A-Za-z0-9-]{10,}\b");
rx!(AWS_ACCESS_KEY_RE, r"\bA[KS]IA[0-9A-Z]{16}\b");
// Keeps the scheme so a masked header still reads as a header; the `=` padding is
// credential bytes and belongs to the match.
rx!(
    BEARER_TOKEN_RE,
    r"(?i)(\bbearer\s+)[A-Za-z0-9._~+/-]{1,}={0,2}"
);
rx!(
    LABELLED_SECRET_RE,
    r#"(?i)\b((?:api[_-]?key|apikey|secret[_-]?key|access[_-]?key|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?token|password|passwd)\s*["']?\s*[:=]\s*["']?)([A-Za-z0-9+/._-]{12,}={0,2})"#
);

/// Mask only the value of a labelled match, keeping its label; flat mask when
/// the match carries no group so a pattern edited later degrades instead of
/// leaking.
fn redact_keep_label(m: &str) -> String {
    let end = LABELLED_SECRET_RE
        .captures(m)
        .or_else(|| BEARER_TOKEN_RE.captures(m))
        .and_then(|c| c.get(1))
        .map(|g| g.end());
    match end {
        Some(end) => format!("{}{REDACT_MASK}", &m[..end]),
        None => REDACT_MASK.to_owned(),
    }
}

pub(crate) static PII: LazyLock<Vec<Detector>> = LazyLock::new(|| {
    vec![
        Detector::new("email", &EMAIL_RE, "EMAIL_ADDRESS", Severity::Medium),
        Detector::new("ipv4", &IPV4_RE, "IP_ADDRESS", Severity::Low).validate(is_public_ipv4),
        Detector::new("id_nik", &NIK_RE, "ID_NIK", Severity::High).validate(luhn),
        Detector::new("credit_card", &CARD_RE, "CREDIT_CARD", Severity::High).validate(luhn),
        Detector::new("iban", &IBAN_RE, "IBAN", Severity::High).validate(valid_iban),
        Detector::new(
            "private_key",
            &PRIVATE_KEY_RE,
            "PRIVATE_KEY",
            Severity::High,
        ),
    ]
});

pub(crate) static INJECTION: LazyLock<Vec<Detector>> = LazyLock::new(|| {
    vec![
        Detector::new(
            "ignore_previous",
            &IGNORE_PREVIOUS_RE,
            "PROMPT_INJECTION",
            Severity::High,
        ),
        Detector::new(
            "role_override",
            &ROLE_OVERRIDE_RE,
            "PROMPT_INJECTION",
            Severity::Medium,
        ),
        Detector::new("jailbreak_dan", &DAN_RE, "JAILBREAK", Severity::High),
        Detector::new(
            "system_leak",
            &SYSTEM_LEAK_RE,
            "SYSTEM_PROMPT_LEAK",
            Severity::High,
        ),
        Detector::new(
            "safety_bypass",
            &SAFETY_BYPASS_RE,
            "SAFETY_BYPASS",
            Severity::High,
        ),
    ]
});

pub(crate) static SECRETS: LazyLock<Vec<Detector>> = LazyLock::new(|| {
    vec![
        // The generic sk- pattern also matches Anthropic and OpenRouter keys; the
        // gate tests each provider's own shape, not its prefix, so a malformed
        // provider key still matches here instead of slipping through.
        Detector::new(
            "openai_key",
            &OPENAI_KEY_RE,
            "OPENAI_API_KEY",
            Severity::High,
        )
        .validate(|m| !ANTHROPIC_KEY_RE.is_match(m) && !OPENROUTER_KEY_RE.is_match(m)),
        Detector::new(
            "anthropic_key",
            &ANTHROPIC_KEY_RE,
            "ANTHROPIC_API_KEY",
            Severity::High,
        ),
        Detector::new(
            "openrouter_key",
            &OPENROUTER_KEY_RE,
            "OPENROUTER_API_KEY",
            Severity::High,
        ),
        Detector::new(
            "google_api_key",
            &GOOGLE_API_KEY_RE,
            "GOOGLE_API_KEY",
            Severity::High,
        ),
        Detector::new(
            "huggingface_token",
            &HF_TOKEN_RE,
            "HUGGINGFACE_TOKEN",
            Severity::High,
        ),
        Detector::new(
            "github_token",
            &GITHUB_TOKEN_RE,
            "GITHUB_TOKEN",
            Severity::High,
        ),
        Detector::new(
            "slack_token",
            &SLACK_TOKEN_RE,
            "SLACK_TOKEN",
            Severity::High,
        ),
        Detector::new(
            "aws_access_key_id",
            &AWS_ACCESS_KEY_RE,
            "AWS_ACCESS_KEY_ID",
            Severity::High,
        ),
        Detector::new(
            "bearer_token",
            &BEARER_TOKEN_RE,
            "BEARER_TOKEN",
            Severity::High,
        )
        .redact(redact_keep_label),
        Detector::new(
            "labelled_secret",
            &LABELLED_SECRET_RE,
            "SECRET_VALUE",
            Severity::Medium,
        )
        .redact(redact_keep_label),
    ]
});

/// Group a detector name belongs to (`pii`, `injection`, `secrets`).
pub(crate) fn group_of(name: &str) -> Option<&'static str> {
    [
        ("pii", &*PII),
        ("injection", &*INJECTION),
        ("secrets", &*SECRETS),
    ]
    .into_iter()
    .find(|(_, list)| list.iter().any(|d| d.name == name))
    .map(|(g, _)| g)
}

/// Apply one detector set to text and return its findings.
pub(crate) fn run(detectors: &[Detector], text: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    for d in detectors {
        for m in d.re.find_iter(text) {
            if d.validate.is_some_and(|v| !v(m.as_str())) {
                continue;
            }
            out.push(Finding {
                detector: d.name.clone(),
                entity: d.entity.to_owned(),
                start: m.start(),
                end: m.end(),
                severity: d.severity,
                redacted: d
                    .redact
                    .map_or_else(|| REDACT_MASK.to_owned(), |f| f(m.as_str())),
            });
        }
    }
    out
}

/// Rewrite text with each finding's span replaced by its redaction. Overlapping
/// spans are skipped (first wins); returns the text and the original values that
/// were actually replaced, in order.
pub fn mask_findings(text: &str, findings: &[Finding]) -> (String, Vec<String>) {
    if findings.is_empty() {
        return (text.to_owned(), Vec::new());
    }
    let mut sorted: Vec<&Finding> = findings.iter().collect();
    sorted.sort_by_key(|f| f.start); // stable, like Go's insertion sort
    let mut applied = Vec::new();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for f in sorted {
        if f.start < cursor || f.end > text.len() || f.start >= f.end {
            continue;
        }
        let (Some(before), Some(orig)) = (text.get(cursor..f.start), text.get(f.start..f.end))
        else {
            continue;
        };
        out.push_str(before);
        out.push_str(&f.redacted);
        applied.push(orig.to_owned());
        cursor = f.end;
    }
    out.push_str(&text[cursor..]);
    (out, applied)
}

/// Luhn checksum over the digits of `s` (non-digits stripped), at least 12 digits.
pub(crate) fn luhn(s: &str) -> bool {
    let (mut sum, mut digits, mut double) = (0u32, 0usize, false);
    for b in s.bytes().rev() {
        if !b.is_ascii_digit() {
            continue;
        }
        digits += 1;
        let mut n = u32::from(b - b'0');
        if double {
            n *= 2;
            if n > 9 {
                n -= 9;
            }
        }
        double = !double;
        sum += n;
    }
    digits >= 12 && sum % 10 == 0
}

/// The mod-97 check an IBAN embeds in its own digits.
pub(crate) fn valid_iban(s: &str) -> bool {
    let (Some(head), Some(tail)) = (s.get(..4), s.get(4..)) else {
        return false;
    };
    let mut sum = 0u32;
    for b in tail.bytes().chain(head.bytes()) {
        match b {
            b'0'..=b'9' => sum = (sum * 10 + u32::from(b - b'0')) % 97,
            b'A'..=b'Z' => sum = (sum * 100 + u32::from(b - b'A' + 10)) % 97,
            _ => return false,
        }
    }
    sum == 1
}

/// Only globally routable addresses count: loopback, private, link-local and
/// reserved space is infrastructure, not personal data.
pub(crate) fn is_public_ipv4(s: &str) -> bool {
    let mut oct = [0u32; 4];
    for (i, part) in s.split('.').enumerate() {
        if i >= 4 || part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let Ok(n) = part.parse::<u32>() else {
            return false;
        };
        if n > 255 {
            return false;
        }
        oct[i] = n;
    }
    !(oct[0] == 0
        || oct[0] == 10
        || oct[0] == 127
        || (oct[0] == 169 && oct[1] == 254)
        || (oct[0] == 172 && (16..=31).contains(&oct[1]))
        || (oct[0] == 192 && oct[1] == 168)
        || oct[0] >= 224)
}
