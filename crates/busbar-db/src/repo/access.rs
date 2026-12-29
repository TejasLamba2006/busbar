use super::{Obj, Repo, now_utc, parse_ts};
use crate::{Result, SqlExt};
use rusqlite::params;
use serde::{Deserialize, Serialize};

pub const MODEL_ACCESS_GROUP_REF_PREFIX: &str = "group:";
pub const MODEL_ACCESS_DENY_ALL: &str = "!*";
const MAX_MODEL_ACCESS_GROUP_NAME_LEN: usize = 256;

/// Model pattern access group.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelAccessGroup {
    pub name: String,
    pub models: Vec<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    #[serde(flatten)]
    pub extra: Obj,
}

impl Repo {
    /// List allowlisted model patterns in lexical order, expanding group references.
    pub fn get_allowed_models(&self, key_id: &str) -> Result<Vec<String>> {
        self.db().with(|c| {
            let mut s = c
                .prepare_cached("SELECT model FROM api_key_model_access WHERE api_key_id=? ORDER BY model")
                .db()?;
            let rows = s.query_map([key_id], |r| r.get::<_, String>(0)).db()?;
            let mut out = Vec::new();
            for row in rows {
                let m = row.db()?.trim().to_owned();
                if !m.is_empty() {
                    out.push(m)
                }
            }
            let mut names = Vec::new();
            let mut has_reference = false;
            let mut seen_names = std::collections::HashSet::new();
            for entry in &out {
                if entry.starts_with(MODEL_ACCESS_GROUP_REF_PREFIX) {
                    has_reference = true;
                }
                if let Some(name) = entry.strip_prefix(MODEL_ACCESS_GROUP_REF_PREFIX)
                    && !name.is_empty() && seen_names.insert(name.to_owned())
                {
                    names.push(name.to_owned());
                }
            }
            if !has_reference {
                return Ok(out);
            }
            let placeholders = std::iter::repeat_n("?", names.len()).collect::<Vec<_>>().join(",");
            let has_table: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='model_access_groups')", [], |row| row.get(0)).db()?;
            let mut groups = std::collections::HashMap::new();
            if has_table && !names.is_empty() {
                let mut stmt = c.prepare(&format!("SELECT name, models FROM model_access_groups WHERE name IN ({placeholders}) ORDER BY name")).db()?;
                let group_rows = stmt.query_map(rusqlite::params_from_iter(names.iter()), |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).db()?;
                for group in group_rows {
                    let (name, members) = group.db()?;
                    groups.insert(name, members);
                }
            }
            let mut result = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for entry in &out {
                if !entry.starts_with(MODEL_ACCESS_GROUP_REF_PREFIX) && seen.insert(entry.clone()) {
                    result.push(entry.clone());
                }
            }
            for name in names {
                if let Some(members) = groups.get(&name) {
                    for member in members.split(',').map(str::trim).filter(|member| !member.is_empty()) {
                        if seen.insert(member.to_owned()) { result.push(member.to_owned()); }
                    }
                }
            }
            if result.is_empty() { result.push(MODEL_ACCESS_DENY_ALL.to_owned()); }
            Ok(result)
        })
    }
    /// Read allowlists for many keys in one query; keys without rows map to empty allowlists.
    pub fn get_allowed_models_for_keys(
        &self,
        key_ids: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<String>>> {
        use std::collections::HashMap;
        let mut out = HashMap::with_capacity(key_ids.len());
        let mut unique = Vec::with_capacity(key_ids.len());
        let mut seen = std::collections::HashSet::with_capacity(key_ids.len());
        for id in key_ids {
            if !id.is_empty() && seen.insert(id.clone()) {
                out.insert(id.clone(), Vec::new());
                unique.push(id.clone());
            }
        }
        if unique.is_empty() {
            return Ok(out);
        }
        self.db().with(|conn| {
            let placeholders = std::iter::repeat_n("?", unique.len()).collect::<Vec<_>>().join(",");
            let mut stmt = conn.prepare(&format!("SELECT api_key_id, model FROM api_key_model_access WHERE api_key_id IN ({placeholders}) ORDER BY api_key_id, model")).db()?;
            let rows = stmt.query_map(rusqlite::params_from_iter(unique.iter()), |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).db()?;
            for row in rows {
                let (id, model) = row.db()?;
                let model = model.trim();
                if !model.is_empty() { out.entry(id).or_default().push(model.to_owned()); }
            }
            Ok(out)
        })
    }

    /// Replace allowlist atomically; empty list restores allow-all behavior.
    pub fn set_allowed_models(&self, key_id: &str, models: &[String]) -> Result<()> {
        if key_id.trim().is_empty() {
            return Err(crate::Error::BadRequest(
                "API key ID is required for model access".into(),
            ));
        }
        self.db().with(|c|{let tx=c.unchecked_transaction().db()?;tx.execute("DELETE FROM api_key_model_access WHERE api_key_id=?",[key_id]).db()?;let now=now_utc();let mut seen=std::collections::HashSet::new();for item in models {let m=item.trim();if !m.is_empty()&&seen.insert(m.to_owned()){tx.execute("INSERT INTO api_key_model_access (api_key_id,model,created_at) VALUES (?,?,?)",params![key_id,m,now]).db()?;}}tx.commit().db()})
    }
    /// Upsert named model access group.
    pub fn set_model_access_group(&self, name: &str, models: &[String]) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.contains(',') || name.len() > MAX_MODEL_ACCESS_GROUP_NAME_LEN {
            return Err(crate::Error::BadRequest(
                "invalid model access group name".into(),
            ));
        }
        if models
            .iter()
            .map(|member| member.trim())
            .any(|member| member.contains(','))
        {
            return Err(crate::Error::BadRequest(
                "model access group members must not contain commas".into(),
            ));
        }
        let now = now_utc();
        let mut seen = std::collections::HashSet::new();
        let joined = models
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && seen.insert((*s).to_owned()))
            .collect::<Vec<_>>()
            .join(",");
        self.db().with(|c|{c.execute("INSERT INTO model_access_groups (name,models,created_at,updated_at) VALUES (?,?,?,?) ON CONFLICT(name) DO UPDATE SET models=excluded.models,updated_at=excluded.updated_at",params![name,joined,now,now]).db()?;Ok(())})
    }
    /// List model access groups by name.
    pub fn get_model_access_groups(&self) -> Result<Vec<ModelAccessGroup>> {
        self.db().with(|c| {
            let mut s = c.prepare("SELECT name,models,created_at,updated_at FROM model_access_groups ORDER BY name").db()?;
            let rows = s.query_map([], |r| {
                let created: String = r.get(2)?;
                let updated: String = r.get(3)?;
                let models: String = r.get(1)?;
                Ok((r.get::<_, String>(0)?, models, created, updated))
            }).db()?;
            rows.map(|row| {
                let (name, models, created, updated) = row.db()?;
                Ok(ModelAccessGroup {
                    name,
                    models: models.split(',').map(str::trim).filter(|model| !model.is_empty()).map(str::to_owned).collect(),
                    created_at: parse_ts(&created).unwrap_or_default(),
                    updated_at: parse_ts(&updated).unwrap_or_default(),
                    extra: Obj::new(),
                })
            }).collect::<Result<Vec<_>>>()
        })
    }
    /// Delete named model access group.
    pub fn delete_model_access_group(&self, name: &str) -> Result<()> {
        self.db().with(|c| {
            c.execute("DELETE FROM model_access_groups WHERE name=?", [name])
                .db()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn group_references_expand_live_and_fail_closed_when_empty() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        repo.set_model_access_group("beta", &["gpt-4o".into(), "anthropic/*".into()])
            .expect("set group");
        repo.set_allowed_models("key", &["group:beta".into(), "gpt-4o".into()])
            .expect("set allowlist");
        assert_eq!(
            repo.get_allowed_models("key").expect("expand"),
            ["gpt-4o", "anthropic/*"]
        );
        repo.set_model_access_group("beta", &[])
            .expect("empty group");
        assert_eq!(
            repo.get_allowed_models("key").expect("pattern survives"),
            ["gpt-4o"]
        );
        repo.set_allowed_models("only", &["group:beta".into()])
            .expect("set group-only allowlist");
        assert_eq!(
            repo.get_allowed_models("only").expect("empty expansion"),
            [MODEL_ACCESS_DENY_ALL]
        );
    }

    #[test]
    fn group_name_and_members_reject_unrepresentable_commas() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        assert!(repo.set_model_access_group("bad,name", &[]).is_err());
        assert!(
            repo.set_model_access_group("name", &["bad,model".into()])
                .is_err()
        );
    }
}
