use super::{Repo, now_utc};
use crate::{Error, Result, SqlExt};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Jailbreak prompt variant linked to generated combo.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JailbreakVariant {
    pub name: String,
    pub prompt: String,
    pub combo_id: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl Repo {
    /// Read jailbreak variant by name.
    pub fn get_variant(&self, name: &str) -> Result<Option<JailbreakVariant>> {
        self.db().with(|c| {
            let raw: Option<String> = c
                .query_row(
                    "SELECT value FROM kv WHERE scope='variant' AND key=?",
                    [name],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            raw.map(|v| serde_json::from_str(&v).map_err(Into::into))
                .transpose()
        })
    }
    /// Create variant and its single-member combo atomically.
    pub fn create_variant(&self, name: &str, backing_model: &str, prompt: &str) -> Result<()> {
        if name.trim().is_empty()
            || prompt.is_empty()
            || backing_model
                .split_once('/')
                .is_none_or(|(provider, model)| provider.is_empty() || model.is_empty())
        {
            return Err(Error::BadRequest("invalid variant".into()));
        }
        if self.get_combo_by_name(backing_model)?.is_some() {
            return Err(Error::BadRequest("variant backing must be a model".into()));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = now_utc();
        let doc = JailbreakVariant {
            name: name.into(),
            prompt: prompt.into(),
            combo_id: id.clone(),
            extra: Map::new(),
        };
        let data = serde_json::to_string(&doc)?;
        let models = serde_json::to_string(&[backing_model])?;
        self.db().with(|c|{let tx=c.unchecked_transaction().db()?;if tx.query_row("SELECT EXISTS(SELECT 1 FROM kv WHERE scope='variant' AND key=?)",[name],|r|r.get::<_,bool>(0)).db()?{return Err(Error::Conflict("variant name already exists".into()))}tx.execute("INSERT INTO combos(id,name,kind,models,customPrompt,createdAt,updatedAt) VALUES(?,?,'variant',?,'',?,?)",params![id,name,models,now,now]).db()?;tx.execute("INSERT INTO kv(scope,key,value) VALUES('variant',?,?)",params![name,data]).db()?;tx.commit().db()})?;
        self.invalidate_jailbreak_ruleset();
        Ok(())
    }
    /// Update variant name, backing model, or prompt; empty values preserve stored values.
    pub fn update_variant(
        &self,
        current_name: &str,
        name: &str,
        backing_model: &str,
        prompt: &str,
    ) -> Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT value FROM kv WHERE scope='variant' AND key=?",
                    [current_name],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            let Some(raw) = raw else {
                return Err(Error::NotFound("variant not found".into()));
            };
            let mut doc: JailbreakVariant = serde_json::from_str(&raw)?;
            if !name.is_empty() {
                doc.name = name.into()
            }
            if !prompt.is_empty() {
                doc.prompt = prompt.into()
            }
            let models = if backing_model.is_empty() {
                let raw: String = tx
                    .query_row(
                        "SELECT models FROM combos WHERE id=?",
                        [&doc.combo_id],
                        |r| r.get(0),
                    )
                    .db()?;
                raw
            } else {
                serde_json::to_string(&[backing_model])?
            };
            let encoded = serde_json::to_string(&doc)?;
            let now = now_utc();
            tx.execute(
                "UPDATE combos SET name=?,models=?,updatedAt=? WHERE id=?",
                params![doc.name, models, now, doc.combo_id],
            )
            .db()?;
            tx.execute(
                "DELETE FROM kv WHERE scope='variant' AND key=?",
                [current_name],
            )
            .db()?;
            tx.execute(
                "INSERT INTO kv(scope,key,value) VALUES('variant',?,?)",
                params![doc.name, encoded],
            )
            .db()?;
            tx.commit().db()
        })?;
        self.invalidate_jailbreak_ruleset();
        Ok(())
    }
    pub(super) fn list_variants(&self) -> Result<Vec<JailbreakVariant>> {
        self.db().with(|conn| {
            let mut stmt = conn
                .prepare("SELECT value FROM kv WHERE scope='variant' ORDER BY key")
                .db()?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0)).db()?;
            rows.filter_map(|row| row.ok())
                .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
                .collect()
        })
    }

    /// Delete variant and its generated combo atomically.
    pub fn delete_variant(&self, name: &str) -> Result<()> {
        self.db().with(|c|{let tx=c.unchecked_transaction().db()?;let id:Option<String>=tx.query_row("SELECT json_extract(value,'$.comboId') FROM kv WHERE scope='variant' AND key=?",[name],|r|r.get(0)).optional().db()?;tx.execute("DELETE FROM kv WHERE scope='variant' AND key=?",[name]).db()?;if let Some(id)=id{tx.execute("DELETE FROM combos WHERE id=?",[id]).db()?;}tx.commit().db()})?;
        self.invalidate_jailbreak_ruleset();
        Ok(())
    }
}
