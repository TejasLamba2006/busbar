//! Pure validation and access helpers for the API-key handlers.

use busbar_db::repo::{is_endpoint_entry, normalize_allow_list};
use serde_json::{Map, Value};

pub(super) const MAX_NAME_LEN: usize = 100;
pub(super) const MAX_NOTE_LEN: usize = 500;
const MAX_METADATA_BYTES: usize = 2048;
const MAX_ALLOWLIST_ENTRIES: usize = 200;
const MAX_ALLOWLIST_ENTRY_LEN: usize = 256;
const MAX_ENDPOINT_ENTRIES: usize = 50;
const MAX_PRICE_CENTS: f64 = 100_000_000_000.0;
const BILLING_CYCLES: [&str; 4] = ["one-off", "monthly", "quarterly", "yearly"];
const METADATA_KEYS: [&str; 7] = [
    "allowedConnections",
    "billingCycle",
    "contact",
    "customerId",
    "notes",
    "priceCents",
    "scopes",
];

pub(super) fn validate_expiry(expires_at: &str) -> Result<(), String> {
    if expires_at.is_empty() || chrono::DateTime::parse_from_rfc3339(expires_at).is_ok() {
        return Ok(());
    }
    Err("expiresAt must be an RFC3339 timestamp such as 2026-12-31T23:59:59Z, or empty for no expiry".into())
}

fn metadata_string(value: &Value, max: usize) -> Result<(), String> {
    let Some(text) = value.as_str() else {
        return Err("must be a string".into());
    };
    if text.trim().is_empty() {
        return Err("must not be empty".into());
    }
    if text.len() > max {
        return Err(format!("must be at most {max} characters"));
    }
    Ok(())
}

fn metadata_rule(key: &str, value: &Value) -> Result<(), String> {
    match key {
        "customerId" => metadata_string(value, 128),
        "contact" | "notes" => metadata_string(value, 500),
        "priceCents" => {
            let cents = value
                .as_f64()
                .filter(|c| c.is_finite() && c.trunc() == *c)
                .ok_or("must be a whole number of cents")?;
            if !(0.0..=MAX_PRICE_CENTS).contains(&cents) {
                return Err(format!("must be between 0 and {MAX_PRICE_CENTS:.0}"));
            }
            Ok(())
        }
        "billingCycle" => {
            let text = value.as_str().ok_or("must be a string")?;
            if BILLING_CYCLES.contains(&text) {
                Ok(())
            } else {
                Err(format!("must be one of {}", BILLING_CYCLES.join(", ")))
            }
        }
        "scopes" => {
            let list = value
                .as_array()
                .filter(|l| !l.is_empty())
                .ok_or("must be a non-empty array")?;
            if list.iter().all(|v| v.as_str() == Some("lease:exclusive")) {
                Ok(())
            } else {
                Err("scopes must be one of lease:exclusive".into())
            }
        }
        _ => {
            let list = value
                .as_array()
                .filter(|l| !l.is_empty())
                .ok_or("must be a non-empty array")?;
            if list.len() > 64 {
                return Err("must list at most 64 connections".into());
            }
            if list
                .iter()
                .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
            {
                Ok(())
            } else {
                Err("every entry must be a connection id".into())
            }
        }
    }
}

/// Resale metadata is a small closed-vocabulary JSON object.
pub(super) fn validate_metadata(meta: &str) -> Result<(), String> {
    if meta.is_empty() {
        return Ok(());
    }
    if meta.len() > MAX_METADATA_BYTES {
        return Err(format!(
            "metadata must be at most {MAX_METADATA_BYTES} bytes"
        ));
    }
    let parsed: Map<String, Value> =
        serde_json::from_str(meta).map_err(|_| "metadata must be a JSON object".to_owned())?;
    let mut keys: Vec<&String> = parsed.keys().collect();
    keys.sort();
    for key in keys {
        if !METADATA_KEYS.contains(&key.as_str()) {
            return Err(format!(
                "metadata has unknown key {key:?} (accepted: {})",
                METADATA_KEYS.join(", ")
            ));
        }
        metadata_rule(key, &parsed[key]).map_err(|why| format!("metadata.{key} {why}"))?;
    }
    Ok(())
}

pub(super) fn is_deny_entry(entry: &str) -> bool {
    busbar_providers::caps::deny_entry(entry).is_some()
}

/// Entries the Node dashboard can express: exact ids only.
fn exact_ids(patterns: &[String]) -> Vec<String> {
    patterns
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty() && !p.contains('*') && !is_deny_entry(p))
        .map(str::to_owned)
        .collect()
}

/// The `access` field: the Busbar columns together with the native and plan patterns. Both are
/// enforced, so either one restricts.
pub(super) fn merged_access(columns: Option<Vec<String>>, patterns: &[String]) -> Value {
    let allow = if patterns.is_empty() {
        match columns {
            None => return serde_json::json!({"restricted": false, "allow": []}),
            Some(list) => list,
        }
    } else {
        let exact = exact_ids(patterns);
        if exact.len() != patterns.len() {
            Vec::new()
        } else {
            union_patterns(&columns.unwrap_or_default(), &exact)
        }
    };
    serde_json::json!({"restricted": true, "allow": allow})
}

pub(super) fn union_patterns(a: &[String], b: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for pattern in a.iter().chain(b) {
        let pattern = pattern.trim();
        if !pattern.is_empty() && !out.iter().any(|seen| seen == pattern) {
            out.push(pattern.to_owned());
        }
    }
    out
}

pub(super) fn clean_patterns(input: &[String]) -> Vec<String> {
    input
        .iter()
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) fn validate_allowlist(models: Vec<String>) -> Result<Vec<String>, String> {
    if models.len() > MAX_ALLOWLIST_ENTRIES {
        return Err(format!(
            "too many model patterns: {}, maximum is {MAX_ALLOWLIST_ENTRIES}",
            models.len()
        ));
    }
    if let Some(long) = models.iter().find(|m| m.len() > MAX_ALLOWLIST_ENTRY_LEN) {
        let head: String = long.chars().take(32).collect();
        return Err(format!(
            "model pattern exceeds {MAX_ALLOWLIST_ENTRY_LEN} characters: {:?}",
            if long.len() <= 32 {
                head
            } else {
                format!("{head}…")
            }
        ));
    }
    Ok(models)
}

/// Busbar's `validateKeyAccessInput`: `Some(list)` restricted to the list, `None` unrestricted.
pub(super) fn validate_key_access(access: &Value) -> Result<Option<Vec<String>>, String> {
    let Some(object) = access.as_object() else {
        return Err("access must be an object { restricted, allow }".into());
    };
    let extra = object
        .keys()
        .filter(|key| *key != "restricted" && *key != "allow")
        .map(String::as_str)
        .collect::<Vec<_>>();
    if !extra.is_empty() {
        return Err(format!("access: unexpected field(s) {}", extra.join(", ")));
    }
    let Some(restricted) = object.get("restricted").and_then(Value::as_bool) else {
        return Err("access.restricted must be a boolean".into());
    };
    let allow = match object.get("allow") {
        None => Vec::new(),
        Some(value) => strings(value).ok_or("access.allow must be an array of strings")?,
    };
    if allow.len() > MAX_ALLOWLIST_ENTRIES {
        return Err(format!(
            "access.allow has more than {MAX_ALLOWLIST_ENTRIES} entries"
        ));
    }
    if allow
        .iter()
        .any(|entry| entry.trim().encode_utf16().count() > MAX_ALLOWLIST_ENTRY_LEN)
    {
        return Err(format!(
            "access.allow entries must be at most {MAX_ALLOWLIST_ENTRY_LEN} characters"
        ));
    }
    Ok(restricted.then(|| normalize_allow_list(allow)))
}

/// Busbar's `validateAllowedEndpointsInput`.
pub(super) fn validate_allowed_endpoints(input: &Value) -> Result<Vec<String>, String> {
    let list = strings(input).ok_or("allowedEndpoints must be an array of strings")?;
    let list = normalize_allow_list(list);
    if list.len() > MAX_ENDPOINT_ENTRIES {
        return Err(format!(
            "allowedEndpoints has more than {MAX_ENDPOINT_ENTRIES} entries"
        ));
    }
    if let Some(bad) = list.iter().find(|entry| !is_endpoint_entry(entry)) {
        return Err(format!("allowedEndpoints: unknown endpoint \"{bad}\""));
    }
    Ok(list)
}

fn strings(value: &Value) -> Option<Vec<&str>> {
    value.as_array()?.iter().map(Value::as_str).collect()
}

/// Body of PUT /api/keys/{id}/models: `{"models": [...]}` or a bare array.
pub(super) fn parse_model_allowlist(body: &[u8]) -> Result<Vec<String>, String> {
    if body.is_empty() {
        return Ok(Vec::new());
    }
    #[derive(serde::Deserialize)]
    struct Wrapped {
        models: Option<Vec<String>>,
    }
    if let Ok(Wrapped {
        models: Some(models),
    }) = serde_json::from_slice(body)
    {
        return validate_allowlist(clean_patterns(&models));
    }
    let bare: Vec<String> =
        serde_json::from_slice(body).map_err(|_| "models must be a string array".to_owned())?;
    validate_allowlist(clean_patterns(&bare))
}
