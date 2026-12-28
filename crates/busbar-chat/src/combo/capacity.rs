use serde_json::Value;
use std::collections::HashSet;

pub const CAPABILITY_KEYS: [&str; 4] = ["vision", "pdf", "audioInput", "videoInput"];
pub const DEFAULT_FALLBACK_MODEL: &str = "oc/mimo-v2.6-flash-free";

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AdapterPool {
    pub enabled: bool,
    pub round_robin: bool,
    pub models: Vec<String>,
}

pub fn normalize_entry(raw: &Value) -> AdapterPool {
    if let Some(models) = raw.as_array() {
        return AdapterPool {
            enabled: true,
            round_robin: false,
            models: models
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("model").and_then(Value::as_str))
                })
                .map(upgrade_legacy)
                .filter(|model| !model.is_empty())
                .collect(),
        };
    }
    let Some(entry) = raw.as_object() else {
        return AdapterPool::default();
    };
    AdapterPool {
        enabled: entry
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        round_robin: entry
            .get("roundRobin")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        models: entry
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(upgrade_legacy)
            .filter(|model| !model.is_empty())
            .collect(),
    }
}

fn upgrade_legacy(model: &str) -> String {
    if model == "oc/mimo-v2.5-free" {
        DEFAULT_FALLBACK_MODEL.into()
    } else {
        model.to_owned()
    }
}

pub fn pools_from_settings(raw: &Value) -> Value {
    // Go `mergeAdapterDefaults`: the declared defaults stand in only when the row carries no pool at all.
    if let Some(pools) = raw
        .get("capacityAdapter")
        .filter(|pools| pools.as_object().is_some_and(|map| !map.is_empty()))
    {
        return pools.clone();
    }
    Value::Object(
        busbar_db::settings::default_settings()
            .capacity_adapter
            .into_iter()
            .map(|(capability, entry)| {
                (
                    capability,
                    serde_json::json!({"enabled": entry.enabled, "roundRobin": entry.round_robin, "models": entry.models}),
                )
            })
            .collect(),
    )
}

pub fn config_for(capability: &str, pools: &Value) -> AdapterPool {
    let Some(entries) = pools.as_object() else {
        return AdapterPool::default();
    };
    let mut entry = normalize_entry(entries.get(capability).unwrap_or(&Value::Null));
    if entry.enabled && entry.models.is_empty() {
        entry.models.push(DEFAULT_FALLBACK_MODEL.into());
    }
    entry
}

pub fn flatten_models(pools: &Value) -> Vec<String> {
    let mut seen = HashSet::new();
    CAPABILITY_KEYS
        .iter()
        .flat_map(|capability| {
            let pool = config_for(capability, pools);
            if pool.enabled {
                pool.models
            } else {
                Vec::new()
            }
        })
        .filter(|model| seen.insert(model.clone()))
        .collect()
}

pub fn strategy_for(pool: &AdapterPool) -> &'static str {
    if pool.enabled && pool.round_robin {
        "round-robin"
    } else {
        "fallback"
    }
}

pub fn model_capabilities(entry: &str) -> Option<crate::combo::routing::ModelCapabilities> {
    let (provider, model) = entry.split_once('/')?;
    let provider = busbar_providers::models::resolve_provider_alias(provider);
    let caps = busbar_providers::caps::get_capabilities_for_model(provider, model);
    Some(crate::combo::routing::ModelCapabilities {
        vision: caps.vision,
        pdf: caps.pdf,
        audio_input: caps.audio_input,
        video_input: caps.video_input,
        tools: caps.tools,
        reasoning: caps.reasoning,
    })
}

#[cfg(test)]
#[path = "capacity_tests.rs"]
mod additional_tests;
