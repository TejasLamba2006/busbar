//! Boundary checks and normalisation for `PUT /api/settings` payloads.

use serde_json::{Map, Value};

const NUMERIC_KEYS: [&str; 26] = [
    "observabilityMaxRecords",
    "observabilityBatchSize",
    "observabilityFlushIntervalMs",
    "observabilityMaxJsonSize",
    "defaultRpm",
    "defaultTpm",
    "defaultConcurrency",
    "rateWindowSeconds",
    "perIpRpm",
    "perIpRph",
    "perIpRpd",
    "perIpConcurrency",
    "retentionDays",
    "maxRequestRecords",
    "usageHistoryRetentionDays",
    "traceTailSampleRate",
    "traceTailSlowMs",
    "rtkMaxLines",
    "rtkMaxChars",
    "headroomTimeoutMs",
    "semanticCacheTTL",
    "semanticCacheMaxEntries",
    "stickyRoundRobinLimit",
    "comboStickyRoundRobinLimit",
    "comboMemberAttemptCap",
    "totalRequestTimeoutMs",
];

/// A quota written as a string would read back as zero, which is "no limit".
pub(super) fn validate_numeric_settings(updates: &Map<String, Value>) -> Result<(), String> {
    if let Some(port) = updates.get("serverPort")
        && !port.as_u64().is_some_and(|port| (1..=65535).contains(&port))
    {
        return Err("serverPort must be an integer between 1 and 65535".into());
    }
    if let Some(mode) = updates.get("claudeClassifierCompat")
        && !matches!(mode.as_str(), Some("off" | "auto" | "always"))
    {
        return Err("claudeClassifierCompat must be off, auto or always".into());
    }
    for key in NUMERIC_KEYS {
        match updates.get(key) {
            None | Some(Value::Null | Value::Number(_)) => {}
            Some(_) => return Err(format!("setting {key} must be a number")),
        }
    }
    Ok(())
}

/// Refuses a per-provider reasoning mode outside the allowed vocabulary.
pub(super) fn validate_provider_thinking(value: Option<&Value>) -> Result<(), String> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let Some(entries) = value.as_object() else {
        return Err("providerThinking must be an object".into());
    };
    for (provider, entry) in entries {
        let Some(entry) = entry.as_object() else {
            return Err(format!("providerThinking[{provider}] must be an object"));
        };
        let mode = entry
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if busbar_translator::thinking::normalize_provider_mode(mode).is_none() {
            return Err(format!(
                "providerThinking[{provider}].mode must be one of {}",
                busbar_translator::thinking::PROVIDER_THINKING_MODES.join(", ")
            ));
        }
    }
    Ok(())
}

/// Rewrites stored modes into the enforced vocabulary.
pub(super) fn normalize_provider_thinking(updates: &mut Map<String, Value>) {
    let Some(entries) = updates
        .get_mut("providerThinking")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for entry in entries.values_mut().filter_map(Value::as_object_mut) {
        let mode = entry
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(normalized) = busbar_translator::thinking::normalize_provider_mode(mode) {
            entry.insert("mode".into(), Value::String(normalized));
        }
    }
}

/// Refuses a hook list the runner could not honour (issue #2715).
pub(super) fn validate_hook_settings(updates: &Map<String, Value>) -> Result<(), String> {
    for key in ["preCallHooks", "postCallHooks"] {
        let Some(value) = updates.get(key).filter(|v| !v.is_null()) else {
            continue;
        };
        let Some(items) = value.as_array() else {
            return Err(format!("setting {key} must be an array"));
        };
        for (index, item) in items.iter().enumerate() {
            let Some(entry) = item.as_object() else {
                return Err(format!("{key}[{index}] must be an object"));
            };
            let url = entry.get("url").and_then(Value::as_str).unwrap_or_default();
            if url.trim().is_empty() {
                return Err(format!("{key}[{index}].url is required"));
            }
            if !matches!(
                entry.get("timeoutMs"),
                None | Some(Value::Null | Value::Number(_))
            ) {
                return Err(format!("{key}[{index}].timeoutMs must be a number"));
            }
            if !matches!(
                entry.get("blocking"),
                None | Some(Value::Null | Value::Bool(_))
            ) {
                return Err(format!("{key}[{index}].blocking must be a boolean"));
            }
        }
    }
    Ok(())
}

const RANKABLE_TIERS: [&str; 7] = ["free", "plus", "pro", "team", "enterprise", "edu", "go"];

/// Keeps only tiers the resolver can rank: lower-cased, de-duplicated, first wins.
/// An absent or null list is left alone; a non-array is dropped.
pub(super) fn apply_codex_plan_order_update(updates: &mut Map<String, Value>) {
    const KEY: &str = "codexPlanOrderTiers";
    let Some(raw) = updates.get(KEY).filter(|v| !v.is_null()) else {
        return;
    };
    let Some(items) = raw.as_array() else {
        updates.remove(KEY);
        return;
    };
    let mut out: Vec<String> = Vec::new();
    for label in items.iter().filter_map(Value::as_str) {
        let label = label.trim().to_ascii_lowercase();
        if RANKABLE_TIERS.contains(&label.as_str()) && !out.contains(&label) {
            out.push(label);
        }
    }
    updates.insert(KEY.into(), serde_json::json!(out));
}
