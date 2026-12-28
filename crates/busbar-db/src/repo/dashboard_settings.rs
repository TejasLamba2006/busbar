use super::Repo;
use crate::{Result, SqlExt};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvEntry {
    pub key: String,
    pub value: String,
}

impl Repo {
    fn kv_scope_changed(&self, scope: &str) {
        match scope {
            "customModels" => self.invalidate_custom_model_extra_body(),
            "pricing" => self.sync_manual_pricing(),
            _ => {}
        }
    }

    /// Pushes kv scope `pricing` (Busbar's manual prices) into the cost calculator. A row that
    /// is not a JSON object prices nothing, as in Busbar's `parseJson(row.value, {}) || {}`.
    pub fn sync_manual_pricing(&self) {
        use busbar_policy::pricing::{ManualPricing, ManualRates, set_manual_pricing};
        match self.get_kv_scope("pricing") {
            Ok(rows) => set_manual_pricing(
                rows.into_iter()
                    .map(|(provider, raw)| {
                        let models = serde_json::from_str::<serde_json::Value>(&raw)
                            .ok()
                            .and_then(|value| {
                                value.as_object().map(|models| {
                                    models
                                        .iter()
                                        .filter_map(|(model, rates)| {
                                            Some((model.clone(), ManualRates::from_json(rates)?))
                                        })
                                        .collect()
                                })
                            })
                            .unwrap_or_default();
                        (provider, models)
                    })
                    .collect::<ManualPricing>(),
            ),
            Err(error) => tracing::warn!(%error, "manual pricing not loaded"),
        }
    }

    /// Pushes the provider node prefixes into the cost calculator; call after a node write.
    pub fn sync_provider_node_prefixes(&self) {
        match self.get_provider_node_prefix_map() {
            Ok(nodes) => busbar_policy::pricing::set_provider_node_prefixes(
                nodes.into_iter().map(|(id, prefix)| (prefix, id)).collect(),
            ),
            Err(error) => tracing::warn!(%error, "provider node prefixes not loaded"),
        }
    }

    /// Loads what the request path reads from process memory instead of the database: the
    /// outbound proxy, manual prices and node prefixes. Boot and a database restore call it.
    pub fn reload_runtime_state(&self) {
        match self.get_settings_raw() {
            Ok(raw) => busbar_core::outbound_proxy::apply_settings(&raw),
            Err(error) => tracing::warn!(%error, "outbound proxy setting not loaded"),
        }
        self.sync_manual_pricing();
        self.sync_provider_node_prefixes();
    }

    pub fn get_kv_scope(&self, scope: &str) -> Result<BTreeMap<String, String>> {
        crate::settings::list_kv(self.db(), scope)
    }

    pub fn get_kv(&self, scope: &str, key: &str) -> Result<String> {
        crate::settings::get_kv(self.db(), scope, key)
    }

    pub fn set_kv(&self, scope: &str, key: &str, value: &str) -> Result<()> {
        crate::settings::set_kv(self.db(), scope, key, value)?;
        self.kv_scope_changed(scope);
        Ok(())
    }

    pub fn set_kv_many(&self, scope: &str, entries: &[KvEntry]) -> Result<()> {
        self.db().with(|conn| {
            let tx=conn.unchecked_transaction().db()?;
            for entry in entries {
                tx.execute("INSERT INTO kv(scope,key,value) VALUES(?,?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value", params![scope,entry.key,entry.value]).db()?;
            }
            tx.commit().db()
        })?;
        self.kv_scope_changed(scope);
        Ok(())
    }

    pub fn delete_kv(&self, scope: &str, key: &str) -> Result<()> {
        crate::settings::delete_kv(self.db(), scope, key)?;
        self.kv_scope_changed(scope);
        Ok(())
    }

    pub fn get_settings_raw(&self) -> Result<serde_json::Map<String, serde_json::Value>> {
        crate::settings::get_settings_raw(self.db())
    }

    pub fn update_settings_raw(
        &self,
        updates: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        crate::settings::update_settings_raw(self.db(), updates)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn bulk_kv_is_atomic_and_settings_merge_preserves_unrelated_values() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        repo.set_kv("scope", "old", "preserve")
            .expect("initial value");
        repo.set_kv_many(
            "scope",
            &[
                KvEntry {
                    key: "one".into(),
                    value: "1".into(),
                },
                KvEntry {
                    key: "two".into(),
                    value: "2".into(),
                },
            ],
        )
        .expect("bulk write");
        assert_eq!(repo.get_kv_scope("scope").expect("read scope").len(), 3);
        let mut updates = serde_json::Map::new();
        updates.insert("newSetting".into(), serde_json::json!(true));
        repo.update_settings_raw(&updates).expect("settings merge");
        let raw = repo.get_settings_raw().expect("read settings");
        assert_eq!(raw.get("newSetting"), Some(&serde_json::json!(true)));
    }
}
