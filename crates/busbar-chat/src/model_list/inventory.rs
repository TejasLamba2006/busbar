//! Go `model_inventory.go`: what `/v1/models` would publish per provider, plus every id already
//! switched off, for the dashboard's Models page.

use std::collections::{BTreeMap, HashSet};

use busbar_db::repo::{CustomModel, ProviderConnection};
use serde::Serialize;
use serde_json::Value;

use super::{
    DisabledIndex, disabled_index, hidden_provider, is_llm_model_entry, is_llm_service_kind, model_disabled,
    strip_model_prefix,
};
use crate::ChatState;

/// Go `CombosModelBucket`.
const COMBOS: &str = "combos";

#[derive(Debug, Serialize)]
pub struct InventoryEntry {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub custom: bool,
    pub disabled: bool,
}

#[derive(Debug, Serialize)]
pub struct InventoryProvider {
    /// The storage alias the `disabledModels` row is written under.
    pub provider: String,
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub connected: bool,
    pub active: bool,
    pub models: Vec<InventoryEntry>,
}

#[derive(Default)]
struct Group {
    id: String,
    prefix: String,
    label: String,
    connected: bool,
    active: bool,
    /// The connection `/v1/models` uses for this provider: the first active row.
    rep: Option<ProviderConnection>,
    customs: Vec<CustomModel>,
    pinned: HashSet<String>,
    live: HashSet<String>,
}

/// Go `inventoryProviderKey`: (storage alias, canonical id, published prefix, label); a provider
/// the registry does not know is its own key and prefix.
fn provider_key(provider: &str) -> (String, String, String, String) {
    let Some(meta) = busbar_providers::registry::get_metadata(provider) else {
        return (provider.into(), provider.into(), provider.into(), provider.into());
    };
    let key = if meta.alias.is_empty() { meta.id } else { meta.alias };
    let prefix = match busbar_providers::registry::provider_alias(meta.id) {
        "" => meta.id,
        alias => alias,
    };
    (key.into(), meta.id.into(), prefix.into(), meta.name.into())
}

/// Go `connectionModelData.EnabledModels`: `providerSpecificData.enabledModels`, else the top-level one.
fn enabled_models(conn: &ProviderConnection) -> Vec<String> {
    let data: Value = serde_json::from_str(&conn.data).unwrap_or(Value::Null);
    let list = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    };
    let nested = list(data.get("providerSpecificData").and_then(|psd| psd.get("enabledModels")));
    if nested.is_empty() { list(data.get("enabledModels")) } else { nested }
}

/// Go `inventoryConnectionModels`: an explicit pin replaces the catalog, otherwise the cached live
/// catalogue (never fetched here) is merged in.
fn connection_models(state: &ChatState, key: &str, group: &mut Group) {
    let Some(conn) = group.rep.as_ref() else {
        return;
    };
    for raw in enabled_models(conn) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let bare = strip_model_prefix(trimmed, &[key, &group.id, &group.prefix, &conn.provider]);
        group.pinned.insert(bare.to_owned());
        group.pinned.insert(trimmed.to_owned());
    }
    if !group.pinned.is_empty() || conn.data.is_empty() {
        return;
    }
    if let Some(models) = state.live_catalog.peek(conn) {
        group.live = models.iter().map(|model| model.id.clone()).collect();
    }
}

/// Go `inventoryModels`: the registry catalog, custom rows, pinned ids, cached live ids and
/// everything already disabled, each with its state.
fn group_models(key: &str, group: &Group, disabled: &DisabledIndex) -> Vec<InventoryEntry> {
    let mut entries = BTreeMap::<String, InventoryEntry>::new();
    let mut add = |id: &str, name: &str, custom: bool| {
        let id = id.trim();
        if id.is_empty() {
            return;
        }
        let entry = entries.entry(id.to_owned()).or_insert_with(|| InventoryEntry {
            id: id.to_owned(),
            name: name.to_owned(),
            custom,
            disabled: false,
        });
        if entry.name.is_empty() {
            entry.name = name.to_owned();
        }
        entry.custom |= custom;
    };
    if group.pinned.is_empty() {
        for model in busbar_providers::models::provider_models_for(&group.prefix).into_iter().flatten() {
            if is_llm_model_entry([&group.prefix, &group.prefix, &group.id], model, false) {
                add(model, "", false);
            }
        }
        for custom in group.customs.iter().filter(|custom| is_llm_service_kind(&custom.model_type)) {
            add(&custom.id, &custom.name, true);
        }
        for id in &group.live {
            add(id, "", false);
        }
    } else {
        // The static catalog is not consulted for a pinned connection: toggles for it would change nothing.
        for id in &group.pinned {
            add(strip_model_prefix(id, &[key, &group.id, &group.prefix]), "", false);
        }
        for custom in group.customs.iter().filter(|custom| is_llm_service_kind(&custom.model_type)) {
            let bare = strip_model_prefix(&custom.id, &[key, &group.id, &group.prefix]);
            if group.pinned.contains(&custom.id) || group.pinned.contains(bare) {
                add(&custom.id, &custom.name, true);
            }
        }
    }
    // The index files a list under the alias, the canonical id and the published prefix alike.
    for name in [key, &group.id, &group.prefix] {
        for id in disabled.get(name).into_iter().flatten().filter(|id| !id.is_empty()) {
            add(id, "", false);
        }
    }
    let mut entries: Vec<_> = entries.into_values().collect();
    for entry in &mut entries {
        entry.disabled = [key, &group.id, &group.prefix]
            .into_iter()
            .any(|name| model_disabled(disabled, name, &entry.id));
    }
    entries
}

/// Go `ChatHandler.ModelInventory`: the provider set is the configured one (connected providers,
/// noAuth providers, providers owning custom models), because a model of a provider nobody
/// connected is not published and its toggle would change nothing.
pub fn model_inventory(state: &ChatState) -> Vec<InventoryProvider> {
    let disabled = disabled_index(&state.repo, None);
    let mut groups = BTreeMap::<String, Group>::new();
    fn ensure(groups: &mut BTreeMap<String, Group>, provider: &str) -> String {
        let (key, id, prefix, label) = provider_key(provider);
        groups.entry(key.clone()).or_insert_with(|| Group {
            id,
            prefix,
            label,
            ..Group::default()
        });
        key
    }
    let connections = state.repo.get_provider_connections("", false).unwrap_or_default();
    let mut touched = Vec::new();
    for conn in connections {
        if conn.provider.is_empty() || hidden_provider(&conn.provider) {
            continue;
        }
        let key = ensure(&mut groups, &conn.provider);
        touched.push((key, conn));
    }
    for (key, conn) in touched {
        let group = groups.get_mut(&key).expect("ensured above");
        group.connected = true;
        if conn.is_active != 0 {
            group.active = true;
            group.rep.get_or_insert(conn);
        }
    }
    for (key, group) in &mut groups {
        connection_models(state, key, group);
    }
    for (provider, config) in busbar_providers::registry::iter() {
        if config.no_auth && !config.hidden {
            ensure(&mut groups, provider);
        }
    }
    for custom in state.repo.get_custom_models().unwrap_or_default() {
        if custom.provider_alias.is_empty() || custom.id.is_empty() || hidden_provider(&custom.provider_alias) {
            continue;
        }
        let key = ensure(&mut groups, &custom.provider_alias);
        groups.get_mut(&key).expect("ensured above").customs.push(custom);
    }

    let mut out = Vec::with_capacity(groups.len() + 1);
    let mut combos: Vec<_> = state
        .repo
        .get_combos()
        .unwrap_or_default()
        .into_iter()
        .filter(|combo| {
            !combo.name.is_empty()
                && combo
                    .kind
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(|kind| kind.is_empty() || kind == "llm")
        })
        .map(|combo| InventoryEntry {
            disabled: model_disabled(&disabled, COMBOS, &combo.name),
            id: combo.name,
            name: String::new(),
            custom: false,
        })
        .collect();
    combos.sort_by(|left, right| left.id.cmp(&right.id));
    if !combos.is_empty() {
        out.push(InventoryProvider {
            provider: COMBOS.into(),
            id: COMBOS.into(),
            kind: COMBOS.into(),
            label: "Combos".into(),
            connected: true,
            active: true,
            models: combos,
        });
    }
    for (key, group) in &groups {
        let models = group_models(key, group, &disabled);
        // An unconnected noAuth provider without chat models is no row an operator can act on.
        if !group.connected && models.is_empty() {
            continue;
        }
        out.push(InventoryProvider {
            provider: key.clone(),
            id: group.id.clone(),
            kind: String::new(),
            label: group.label.clone(),
            connected: group.connected,
            active: group.active,
            models,
        });
    }
    // Combos first like /v1/models, then active, connected, label.
    out.sort_by(|left, right| {
        (right.kind == COMBOS)
            .cmp(&(left.kind == COMBOS))
            .then(right.active.cmp(&left.active))
            .then(right.connected.cmp(&left.connected))
            .then_with(|| left.label.to_lowercase().cmp(&right.label.to_lowercase()))
    });
    out
}
