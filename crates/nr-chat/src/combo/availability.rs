//! Per-dispatch snapshot of what a combo may still use: models the operator disabled and
//! providers whose connections are all switched off (Go `combo_availability.go`).

use std::collections::HashMap;

use nr_db::repo::Repo;
use nr_providers::registry::{provider_alias, resolve_alias};

use crate::model_list::{DisabledIndex, disabled_index};

pub(crate) const ALL_UNAVAILABLE_BODY: &str = r#"{"error":{"message":"all combo models are currently disabled or unavailable","type":"service_unavailable","code":503}}"#;

#[derive(Debug, Default)]
pub struct ComboAvailability {
    pub disabled: DisabledIndex,
    /// `None` when the status read failed: the provider gate is skipped then.
    pub provider_active: Option<HashMap<String, bool>>,
    node_id_to_prefix: HashMap<String, String>,
    prefix_to_node_id: HashMap<String, String>,
}

impl ComboAvailability {
    /// The snapshot for a request made by `client` (a client account, or `None` for the
    /// operator's keys): its own disabled models count besides the operator's, and only its own
    /// connections decide whether a provider is switched off.
    pub fn load(repo: &Repo, client: Option<&nr_db::repo::ClientScope>) -> Self {
        let client = client.map(|client| client.key_id.as_str());
        let mut avail = Self {
            disabled: disabled_index(repo, client),
            provider_active: repo.provider_active_status_in_scope(client).ok(),
            ..Self::default()
        };
        if let Ok(prefixes) = repo.get_provider_node_prefix_map() {
            avail.prefix_to_node_id = prefixes
                .iter()
                .map(|(id, prefix)| (prefix.clone(), id.clone()))
                .collect();
            avail.node_id_to_prefix = prefixes;
        }
        avail
    }

    pub fn is_entry_available(&self, entry: &str) -> bool {
        let Some((prefix, model_id)) = entry.split_once('/') else {
            return true;
        };
        if prefix.is_empty() || model_id.is_empty() {
            return true;
        }
        let mut disabled_keys = vec![prefix];
        let provider_key;
        if let Some(node_id) = self.prefix_to_node_id.get(prefix) {
            provider_key = node_id.as_str();
            disabled_keys.push(node_id);
        } else if let Some(node_prefix) = self.node_id_to_prefix.get(prefix) {
            provider_key = prefix;
            if !node_prefix.is_empty() {
                disabled_keys.push(node_prefix);
            }
        } else {
            let canon = resolve_alias(prefix);
            provider_key = canon;
            if !canon.is_empty() && canon != prefix {
                disabled_keys.push(canon);
            }
            let alias = provider_alias(canon);
            if !alias.is_empty() && alias != prefix && alias != canon {
                disabled_keys.push(alias);
            }
        }
        if !model_id.contains('/') {
            let qualified = format!("{prefix}/{model_id}");
            let hit = disabled_keys.iter().any(|key| {
                self.disabled
                    .get(*key)
                    .is_some_and(|set| set.contains(model_id) || set.contains(&qualified))
            });
            if hit {
                return false;
            }
        }
        if let Some(active) = &self.provider_active {
            let status = active.get(provider_key).or_else(|| {
                (prefix != provider_key)
                    .then(|| active.get(prefix))
                    .flatten()
            });
            if status == Some(&false) {
                return false;
            }
        }
        true
    }

    /// Splits `entries` into the ones a combo may still try and the ones it must skip.
    pub fn filter_models(&self, entries: &[String]) -> (Vec<String>, Vec<String>) {
        entries
            .iter()
            .cloned()
            .partition(|entry| self.is_entry_available(entry))
    }
}
