use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const ALLOWED_HOSTS: &[&str] = &["accounts.google.com", "docs.google.com", "forms.gle"];
static APPEAL_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)https:(?:\\/\/|//)(?:accounts\.google\.com|forms\.gle|docs\.google\.com(?:/|\\/)forms)(?:/|\\/)(?:[^\s"'\\<>]|\\/)*"#).unwrap()
});
static REDACT_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)https:(?:\\/\/|//)(?:accounts\.google\.com|forms\.gle|docs\.google\.com(?:/|\\/)forms)(?:/|\\/)[^\s"<>]*"#).unwrap()
});

/// Reports Google Cloud Code's permanent Antigravity terms-of-service ban.
pub fn is_antigravity_tos_violation(status: u16, body: &[u8]) -> bool {
    if status != 403 {
        return false;
    }
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    if text.contains("disabled in this account for violation") {
        return true;
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let error = &parsed["error"];
    error["details"].as_array().is_some_and(|details| {
        details.iter().any(|detail| {
            detail["reason"] == "TOS_VIOLATION"
                || (detail["domain"] == "cloudcode-pa.googleapis.com"
                    && error["status"] == "PERMISSION_DENIED")
        })
    })
}

/// Extracts and validates first Google appeal link from the upstream error payload.
pub fn extract_appeal_url(body: &[u8]) -> Option<String> {
    let parsed = serde_json::from_slice::<Value>(body).ok()?;
    let mut candidates = Vec::new();
    if let Some(details) = parsed["error"]["details"].as_array() {
        for detail in details {
            let metadata = &detail["metadata"];
            for key in ["appeal_url", "appealUrl", "validation_url", "validationUrl"] {
                if let Some(value) = metadata[key].as_str().filter(|value| !value.is_empty()) {
                    candidates.push(value);
                }
            }
        }
    }
    for value in [
        parsed["error"]["appeal_url"].as_str(),
        parsed["appeal_url"].as_str(),
    ]
    .into_iter()
    .flatten()
    {
        candidates.push(value);
    }
    candidates
        .into_iter()
        .filter_map(|raw| {
            APPEAL_URL
                .find(raw)
                .map(|matched| matched.as_str().replace("\\/", "/"))
        })
        .find(|url| is_google_appeal_url(url))
}

/// Accepts only HTTPS URLs on Google's appeal hosts and Docs Forms paths.
pub fn is_google_appeal_url(raw: &str) -> bool {
    let normalized = raw.replace("\\/", "/");
    let Ok(url) = url::Url::parse(&normalized) else {
        return false;
    };
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    ALLOWED_HOSTS.contains(&host.as_str())
        && (host != "docs.google.com" || url.path().starts_with("/forms/"))
}

/// Reports permanent account-deactivation wording, scoped TOS reasons included.
pub fn looks_like_account_deactivated(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "account_deactivated",
        "account has been deactivated",
        "account has been disabled",
        "your account has been suspended",
        "this service has been disabled in this account for violation",
        "this service has been disabled in this account",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
        || (lower.contains("tos_violation") && lower.contains("cloudcode-pa"))
}

/// Redacts Google appeal links before error text is stored or logged.
pub fn redact_appeal_urls(text: &str) -> String {
    REDACT_URL
        .replace_all(text, "[verification-url]")
        .into_owned()
}
