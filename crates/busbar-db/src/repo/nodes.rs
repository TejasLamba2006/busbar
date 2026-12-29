use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Obj, Repo, now_utc};
use crate::{CachedSql, Result, SqlExt};

/// Provider deployment node row with opaque JSON payload.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderNode {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub data: Value,
    pub created_at: String,
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Obj,
}

/// Parsed provider node routing configuration.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderNodeData {
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub api_type: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub media_enabled: Option<bool>,
    #[serde(default)]
    pub is_media_active: Option<bool>,
    #[serde(default)]
    pub disabled_kinds: Vec<String>,
    #[serde(flatten)]
    pub extra: Obj,
}

impl ProviderNodeData {
    /// Whether media routing is enabled for optional service kind.
    pub fn is_media_active(&self, kind: Option<&str>) -> bool {
        self.media_enabled != Some(false)
            && self.is_media_active != Some(false)
            && !kind.is_some_and(|k| {
                self.disabled_kinds
                    .iter()
                    .any(|disabled| disabled == "media" || disabled == k)
            })
    }

    pub fn from_json(raw: &str) -> Self {
        serde_json::from_str(raw).unwrap_or_default()
    }
}

impl Repo {
    /// List nodes in creation order.
    pub fn get_provider_nodes(&self) -> Result<Vec<ProviderNode>> {
        self.db().note_read(crate::ReadKind::ProviderNodes);
        self.db().with(|c| {
            let mut stmt = c.prepare_cached("SELECT id, type, name, data, createdAt, updatedAt FROM providerNodes ORDER BY createdAt ASC").db()?;
            let rows = stmt.query_map([], |r| {
                let raw: String = r.get(3)?;
                Ok(ProviderNode { id:r.get(0)?, r#type:r.get(1)?, name:r.get(2)?, data:serde_json::from_str(&raw).unwrap_or(Value::String(raw)), created_at:r.get(4)?, updated_at:r.get(5)?, extra:Obj::new() })
            }).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    /// Find node by ID.
    pub fn get_provider_node_by_id(&self, id: &str) -> Result<Option<ProviderNode>> {
        self.db().with(|c| c.query_row_cached("SELECT id, type, name, data, createdAt, updatedAt FROM providerNodes WHERE id = ? LIMIT 1", [id], |r| {
            let raw:String=r.get(3)?;
            Ok(ProviderNode {id:r.get(0)?,r#type:r.get(1)?,name:r.get(2)?,data:serde_json::from_str(&raw).unwrap_or(Value::String(raw)),created_at:r.get(4)?,updated_at:r.get(5)?,extra:Obj::new()})
        }).optional().db())
    }

    pub fn get_provider_node_by_prefix(
        &self,
        prefix: &str,
    ) -> Result<Option<(ProviderNode, ProviderNodeData)>> {
        if prefix.is_empty() {
            return Ok(None);
        }
        let nodes = self.get_provider_nodes()?;
        Ok(nodes.into_iter().find_map(|node| {
            let data = ProviderNodeData::from_json(&node.data.to_string());
            (data.prefix == prefix).then_some((node, data))
        }))
    }

    pub fn get_provider_node_prefix_map(
        &self,
    ) -> Result<std::collections::HashMap<String, String>> {
        Ok(self
            .get_provider_nodes()?
            .into_iter()
            .filter_map(|node| {
                let data = ProviderNodeData::from_json(&node.data.to_string());
                (!data.prefix.is_empty()).then_some((node.id, data.prefix))
            })
            .collect())
    }

    /// Insert provider node.
    pub fn create_provider_node(
        &self,
        id: &str,
        node_type: Option<&str>,
        name: Option<&str>,
        data: &Obj,
    ) -> Result<()> {
        let raw = serde_json::to_string(data)?;
        let now = now_utc();
        self.db().with(|c| { c.execute("INSERT INTO providerNodes (id, type, name, data, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?)", params![id,node_type,name,raw,now,now]).db()?; Ok(()) })?;
        self.sync_provider_node_prefixes();
        Ok(())
    }

    /// Update node name and merge `data` into the stored payload. The fields a dashboard edit
    /// owns (`prefix`, `apiType`, `baseUrl`, `customJson`) are replaced, absent ones removed; any
    /// other member (Busbar's `serviceKinds`, fields of a newer release) stays.
    pub fn update_provider_node(&self, id: &str, name: &str, data: &Obj) -> Result<()> {
        let now = now_utc();
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let stored: Option<String> = tx
                .query_row("SELECT data FROM providerNodes WHERE id = ?", [id], |r| r.get(0))
                .optional()
                .db()?;
            let mut merged = stored.as_deref().map(super::data_map).unwrap_or_default();
            for owned in ["prefix", "apiType", "baseUrl", "customJson"] {
                merged.remove(owned);
            }
            merged.extend(data.iter().map(|(key, value)| (key.clone(), value.clone())));
            tx.execute(
                "UPDATE providerNodes SET name = ?, data = ?, updatedAt = ? WHERE id = ?",
                params![name, serde_json::to_string(&merged)?, now, id],
            )
            .db()?;
            tx.commit().db()
        })?;
        self.sync_provider_node_prefixes();
        Ok(())
    }

    /// Delete node, associated connections, custom models, and combo legs atomically.
    pub fn delete_provider_node(&self, id: &str) -> Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let raw: Option<String> = tx
                .query_row("SELECT data FROM providerNodes WHERE id=?", [id], |r| {
                    r.get(0)
                })
                .optional()
                .db()?;
            let Some(raw) = raw else {
                return Ok(());
            };
            let prefix = serde_json::from_str::<ProviderNodeData>(&raw)
                .ok()
                .map(|d| d.prefix)
                .unwrap_or_default();
            tx.execute("DELETE FROM providerConnections WHERE provider=?", [id])
                .db()?;
            let mut stmt = tx
                .prepare("SELECT key,value FROM kv WHERE scope='customModels'")
                .db()?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .db()?;
            let mut remove = Vec::new();
            for row in rows {
                let (key, value) = row.db()?;
                let alias = key.split(['|', '/']).next().unwrap_or("");
                let value_alias = serde_json::from_str::<Value>(&value)
                    .ok()
                    .and_then(|v| {
                        v.get("providerAlias")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_default();
                if alias == id || value_alias == id {
                    remove.push(key);
                }
            }
            drop(stmt);
            for key in remove {
                tx.execute("DELETE FROM kv WHERE scope='customModels' AND key=?", [key])
                    .db()?;
            }
            let mut combos = tx.prepare("SELECT id,models FROM combos").db()?;
            let rows = combos
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .db()?;
            let mut updates = Vec::new();
            for row in rows {
                let (combo_id, raw_models) = row.db()?;
                let Ok(models) = serde_json::from_str::<Vec<Value>>(&raw_models) else {
                    continue;
                };
                let filtered = models
                    .into_iter()
                    .filter(|entry| {
                        let model = entry
                            .as_str()
                            .or_else(|| entry.get("model").and_then(Value::as_str))
                            .unwrap_or("");
                        let provider = model.split_once('/').map(|(p, _)| p).unwrap_or("");
                        provider != id && (prefix.is_empty() || provider != prefix)
                    })
                    .collect::<Vec<_>>();
                if serde_json::to_string(&filtered)? != raw_models {
                    updates.push((combo_id, serde_json::to_string(&filtered)?));
                }
            }
            drop(combos);
            for (combo_id, models) in updates {
                tx.execute(
                    "UPDATE combos SET models=?,updatedAt=? WHERE id=?",
                    params![models, now_utc(), combo_id],
                )
                .db()?;
            }
            tx.execute("DELETE FROM providerNodes WHERE id=?", [id])
                .db()?;
            tx.commit().db()
        })?;
        self.sync_provider_node_prefixes();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;
    #[test]
    fn update_keeps_members_the_edit_does_not_own() {
        let (_file, repo) = fixtures::repo().expect("fixture database");
        let mut data = Obj::new();
        data.insert("prefix".into(), Value::String("old".into()));
        data.insert("customJson".into(), serde_json::json!({"a": 1}));
        data.insert("serviceKinds".into(), serde_json::json!(["llm", "embedding"]));
        data.insert("futureField".into(), serde_json::json!({"x": [1]}));
        repo.create_provider_node("node", Some("openai-compatible"), Some("Local"), &data)
            .expect("create");
        let mut edit = Obj::new();
        edit.insert("prefix".into(), Value::String("new".into()));
        edit.insert("baseUrl".into(), Value::String("http://x/v1".into()));
        repo.update_provider_node("node", "Renamed", &edit).expect("update");
        let node = repo.get_provider_node_by_id("node").expect("read").expect("node");
        assert_eq!(node.name.as_deref(), Some("Renamed"));
        assert_eq!(node.data["prefix"], "new");
        assert_eq!(node.data["baseUrl"], "http://x/v1");
        assert!(node.data.get("customJson").is_none(), "a field the edit owns and omits is removed");
        assert_eq!(node.data["serviceKinds"], serde_json::json!(["llm", "embedding"]));
        assert_eq!(node.data["futureField"], serde_json::json!({"x": [1]}));
    }

    #[test]
    fn node_roundtrip_and_media_defaults() {
        let (_file, repo) = fixtures::repo().expect("fixture database");
        let mut data = Obj::new();
        data.insert("prefix".into(), Value::String("local".into()));
        data.insert("privateOption".into(), Value::Bool(true));
        repo.create_provider_node("node", Some("openai"), Some("Local"), &data)
            .expect("create");
        let node = repo
            .get_provider_node_by_id("node")
            .expect("read")
            .expect("node");
        assert_eq!(node.name.as_deref(), Some("Local"));
        assert_eq!(node.data["privateOption"], true);
        assert!(ProviderNodeData::default().is_media_active(None));
        let disabled = ProviderNodeData {
            disabled_kinds: vec!["image".into()],
            ..Default::default()
        };
        assert!(!disabled.is_media_active(Some("image")));
    }
}
