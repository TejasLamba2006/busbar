//! Qoder friendly-name resolution (Go `qoder_aliases.go`).
//!
//! Clients send marketing names ("qwen3.8-flash", "glm-5.2") while the model list publishes
//! opaque keys (qfmodel, gm51model). The live catalog's display names decide first; the static
//! table covers the window before the first fetch. An id neither knows passes through.

use std::collections::HashMap;

use serde_json::{Map, Value};

/// Friendly model names to the raw keys Qoder serves; lookup folds case.
pub(crate) const MODEL_ALIASES: &[(&str, &str)] = &[
    ("qwen3.8-flash", "qfmodel"),
    ("qwen3.8-max", "qmodel_38max"),
    ("qwen3.7-max", "qmodel_latest"),
    ("qwen3.7-plus", "qmodel"),
    ("deepseek-v4-pro", "dmodel"),
    ("deepseek-v4-flash", "dfmodel"),
    ("glm-5.2", "gm51model"),
    ("kimi-k2.7", "kmodel"),
    ("minimax-m3", "mmodel"),
];

/// Keeps a runaway display name out of a route path.
const MAX_ADVERTISED_ID_LEN: usize = 64;

pub(crate) fn static_alias(key: &str) -> Option<&'static str> {
    let lower = key.to_lowercase();
    MODEL_ALIASES
        .iter()
        .find(|(alias, _)| *alias == lower)
        .map(|(_, raw)| *raw)
}

/// Go `QoderAdvertisedID`: transcribes a display name into an id the gateway may advertise next
/// to the raw key, or `""` when it cannot be carried (foreign character, over-long, or no more
/// than the key already says).
pub fn advertised_id(display_name: &str, key: &str) -> String {
    let lowered = display_name.to_lowercase();
    let id = lowered
        .split(|character: char| character.is_whitespace() || character == '-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if id.is_empty() || id.len() > MAX_ADVERTISED_ID_LEN {
        return String::new();
    }
    let mut has_alnum = false;
    for character in id.chars() {
        match character {
            'a'..='z' | '0'..='9' => has_alnum = true,
            '.' | '_' | '-' => {}
            _ => return String::new(),
        }
    }
    if !has_alnum || id.eq_ignore_ascii_case(key) {
        return String::new();
    }
    id
}

/// Go `qoderCatalogNames`: the advertised-id to raw-key map of one snapshot. Every key maps to
/// itself; a display name is accepted only when no key and no earlier name holds it. Names are
/// weighed in raw-key order so two models sharing a name cannot reshuffle between fetches.
pub(crate) fn catalog_names(
    raw_configs: &HashMap<String, Map<String, Value>>,
) -> HashMap<String, String> {
    let mut keys = raw_configs.keys().cloned().collect::<Vec<_>>();
    keys.sort();
    let mut names = keys
        .iter()
        .map(|key| (key.clone(), key.clone()))
        .collect::<HashMap<_, _>>();
    for key in &keys {
        let display = raw_configs[key]
            .get("display_name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let id = advertised_id(display, key);
        if !id.is_empty() {
            names.entry(id).or_insert_with(|| key.clone());
        }
    }
    names
}

/// Go `qoderCatalogKeyFromNames`: exact first, then lowercase.
pub(crate) fn key_from_names(names: &HashMap<String, String>, id: &str) -> Option<String> {
    names
        .get(id)
        .or_else(|| names.get(&id.to_lowercase()))
        .cloned()
}
