use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::{ProviderNode, Repo};
use crate::{Error, Result, SqlExt};

fn custom_model_key(rest: &str) -> String {
    let rest = rest.trim_start_matches(['|', '/']);
    let parts = rest.split('|').collect::<Vec<_>>();
    parts.first().copied().unwrap_or_default().to_owned()
}

/// Rewrites only fully qualified members of custom models that moved with the node (Go renameComboMembers).
fn rename_combo_members(
    tx: &rusqlite::Transaction<'_>,
    moved: &[(String, String)],
) -> Result<()> {
    if moved.is_empty() {
        return Ok(());
    }
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='combos')",
            [],
            |row| row.get(0),
        )
        .db()?;
    if !exists {
        return Ok(());
    }
    let mut statement = tx.prepare("SELECT id,models FROM combos").db()?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    drop(statement);
    for (id, raw) in rows {
        let Ok(mut models) = serde_json::from_str::<Vec<Value>>(&raw) else {
            continue;
        };
        let mut changed = false;
        for entry in &mut models {
            let model = entry.as_str().map(str::to_owned).or_else(|| {
                entry
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
            let Some(model) = model else { continue };
            let renamed = moved
                .iter()
                .find_map(|(from, to)| (model == *from).then_some(to.clone()));
            if let Some(renamed) = renamed {
                if entry.is_string() {
                    *entry = Value::String(renamed);
                } else if let Some(object) = entry.as_object_mut() {
                    object.insert("model".into(), Value::String(renamed));
                }
                changed = true;
            }
        }
        if changed {
            tx.execute(
                "UPDATE combos SET models=? WHERE id=?",
                params![serde_json::to_string(&models)?, id],
            )
            .db()?;
        }
    }
    Ok(())
}

impl Repo {
    /// Rename node and carry provider references in same transaction.
    pub fn rename_provider_node(&self, old_id: &str, new_id: &str) -> Result<ProviderNode> {
        if old_id == new_id {
            return self
                .get_provider_node_by_id(old_id)?
                .ok_or_else(|| Error::NotFound("provider node not found".into()));
        }
        self.db().with(|c| {
            let tx=c.unchecked_transaction().db()?;
            let found:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM providerNodes WHERE id=?)",[old_id],|r|r.get(0)).db()?;
            if !found{return Err(Error::NotFound("provider node not found".into()));}
            let taken:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM providerNodes WHERE id=?)",[new_id],|r|r.get(0)).db()?;
            if taken{return Err(Error::Conflict("provider node id already in use".into()));}
            let has_table = |table: &str| -> Result<bool> {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
                    [table],
                    |row| row.get(0),
                ).db()
            };
            if has_table("providerConnections")? {
                tx.execute("UPDATE providerConnections SET provider=? WHERE provider=?", params![new_id, old_id]).db()?;
            }
            let has_kv = has_table("kv")?;
            let has_custom_models = has_kv;
            let entries = if has_custom_models {
                let mut rows = tx.prepare("SELECT key,value FROM kv WHERE scope='customModels'").db()?;
                rows.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?
            } else {
                Vec::new()
            };
            let mut changed = Vec::new();
            let mut moved_models = Vec::new();
            for (key, value) in entries {
                let rest = key.strip_prefix(old_id).filter(|rest| rest.starts_with(['|', '/']));
                let alias_matches = rest.is_some();
                let parsed = serde_json::from_str::<Value>(&value).ok();
                let value_alias = parsed
                    .as_ref()
                    .and_then(|value| value.get("providerAlias"))
                    .and_then(Value::as_str);
                if !alias_matches && value_alias != Some(old_id) {
                    continue;
                }
                let new_key = if let Some(rest) = rest {
                    let model = custom_model_key(rest);
                    moved_models.push((format!("{old_id}/{model}"), format!("{new_id}/{model}")));
                    format!("{new_id}{rest}")
                } else {
                    key.clone()
                };
                let new_value = if value_alias == Some(old_id) {
                    let mut value = parsed.unwrap_or(Value::Null);
                    if let Some(object) = value.as_object_mut() {
                        object.insert("providerAlias".into(), Value::String(new_id.into()));
                    }
                    serde_json::to_string(&value)?
                } else {
                    value
                };
                changed.push((key, new_key, new_value));
            }
            for (old, _, _) in &changed {
                tx.execute("DELETE FROM kv WHERE scope='customModels' AND key=?", [old]).db()?;
            }
            for (_, key, value) in changed {
                tx.execute("INSERT INTO kv(scope,key,value) VALUES('customModels',?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value", params![key, value]).db()?;
            }
            if has_kv {
                if let Some(value) = tx.query_row(
                    "SELECT value FROM kv WHERE scope='disabledModels' AND key=?", [old_id], |row| row.get::<_, String>(0),
                ).optional().db()? {
                    tx.execute("DELETE FROM kv WHERE scope='disabledModels' AND key=?", [old_id]).db()?;
                    tx.execute("INSERT INTO kv(scope,key,value) VALUES('disabledModels',?,?)", params![new_id, value]).db()?;
                }
                let mut aliases = tx.prepare("SELECT key,value FROM kv WHERE scope='modelAliases'").db()?;
                let rows = aliases.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
                drop(aliases);
                for (key, value) in rows {
                    let target = serde_json::from_str::<String>(&value).unwrap_or_else(|_| value.clone());
                    let rewritten = target.strip_prefix(&format!("{old_id}/")).map(|rest| format!("{new_id}/{rest}"));
                    if let Some(value) = &rewritten {
                        tx.execute("UPDATE kv SET value=? WHERE scope='modelAliases' AND key=?", params![serde_json::to_string(value)?, key]).db()?;
                    }
                    if key == old_id {
                        tx.execute("DELETE FROM kv WHERE scope='modelAliases' AND key=?", [old_id]).db()?;
                        let target = rewritten.unwrap_or(target);
                        tx.execute("INSERT INTO kv(scope,key,value) VALUES('modelAliases',?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value", params![new_id, serde_json::to_string(&target)?]).db()?;
                    }
                }
            }
            rename_combo_members(&tx, &moved_models)?;
            for table in ["usageHistory", "requestDetails"] {
                let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)", [table], |row| row.get(0)).db()?;
                if exists {
                    tx.execute(&format!("UPDATE {table} SET provider=? WHERE provider=?"), params![new_id, old_id]).db()?;
                }
            }
            let settings = if has_table("settings")? {
                tx.query_row("SELECT data FROM settings WHERE id=1", [], |row| row.get::<_, String>(0)).optional().db()?
            } else {
                None
            };
            if let Some(settings) = settings
                && let Ok(Value::Object(mut object)) = serde_json::from_str::<Value>(&settings)
            {
                let mut changed = false;
                for field in ["providerStrategies", "providerOverrides"] {
                    if let Some(Value::Object(map)) = object.get_mut(field)
                        && let Some(value) = map.remove(old_id)
                    {
                        map.entry(new_id).or_insert(value);
                        changed = true;
                    }
                }
                if changed {
                    tx.execute("UPDATE settings SET data=? WHERE id=1", [serde_json::to_string(&object)?]).db()?;
                }
            }
            tx.execute("UPDATE providerNodes SET id=? WHERE id=?", params![new_id, old_id]).db()?;
            tx.commit().db()?;
            Ok(())
        })?;
        self.invalidate_custom_model_extra_body();
        self.sync_provider_node_prefixes();

        self.get_provider_node_by_id(new_id)?
            .ok_or_else(|| Error::NotFound("provider node not found".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::Obj;
    use crate::repo::fixtures;
    #[test]
    fn rename_carries_connections_models_and_history() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let mut data = super::super::Obj::new();
        data.insert("prefix".into(), Value::String("pn".into()));
        repo.create_provider_node("old", Some("openai"), Some("Old"), &data)
            .expect("create node");
        repo.create_provider_connection(
            "conn",
            "old",
            "oauth",
            "",
            None,
            &super::super::Obj::new(),
        )
        .expect("connection");
        repo.db().with(|c|{c.execute("INSERT INTO kv(scope,key,value) VALUES('customModels','old|model|chat','{\"providerAlias\":\"old\"}')",[]).map_err(|e|crate::Error::Db(e.to_string()))?;Ok(())}).expect("custom model");
        repo.rename_provider_node("old", "new").expect("rename");
        assert!(
            repo.get_provider_connection_by_id("conn")
                .expect("connection row")
                .is_some_and(|c| c.provider == "new")
        );
        let exists:bool=repo.db().with(|c|c.query_row("SELECT EXISTS(SELECT 1 FROM kv WHERE scope='customModels' AND key='new|model|chat')",[],|r|r.get(0)).map_err(|e|crate::Error::Db(e.to_string()))).expect("custom model key");
        assert!(exists);
    }

    #[test]
    fn rename_returns_not_found_and_conflict_without_partial_changes() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        repo.create_provider_node("source", Some("openai"), Some("Source"), &Obj::new())
            .expect("source");
        repo.create_provider_node("target", Some("openai"), Some("Target"), &Obj::new())
            .expect("target");
        assert!(matches!(
            repo.rename_provider_node("missing", "free"),
            Err(crate::Error::NotFound(_))
        ));
        assert!(matches!(
            repo.rename_provider_node("source", "target"),
            Err(crate::Error::Conflict(_))
        ));
        assert!(
            repo.get_provider_node_by_id("source")
                .expect("source lookup")
                .is_some()
        );
    }

    #[test]
    fn rename_updates_qualified_combo_members_only_for_moved_custom_models() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        repo.create_provider_node("old", Some("openai"), Some("Old"), &Obj::new())
            .expect("node");
        repo.db().with(|conn| {
            conn.execute("INSERT INTO kv(scope,key,value) VALUES('customModels','old|model|llm','{}')", []).map_err(|error| crate::Error::Db(error.to_string()))?;
            conn.execute("INSERT INTO combos(id,name,models,customPrompt,createdAt,updatedAt) VALUES('c','combo','[\"old/model\",\"old/unrelated\",\"model\"]','','n','n')", []).map_err(|error| crate::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed rows");
        repo.rename_provider_node("old", "new").expect("rename");
        let models: String = repo
            .db()
            .with(|conn| {
                conn.query_row("SELECT models FROM combos WHERE id='c'", [], |row| {
                    row.get(0)
                })
                .map_err(|error| crate::Error::Db(error.to_string()))
            })
            .expect("combo models");
        assert_eq!(models, r#"["new/model","old/unrelated","model"]"#);
    }
}
