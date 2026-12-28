use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::Repo;
use crate::{Result, SqlExt};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapOverrideRow {
    pub provider: String,
    pub model: String,
    pub caps_override: String,
}

impl Repo {
    pub fn get_model_cap_override(
        &self,
        provider: &str,
        model: &str,
    ) -> Result<Option<ModelCapOverrideRow>> {
        if provider.is_empty() || model.is_empty() {
            return Ok(None);
        }
        self.db().with(|conn| {
            let raw = conn.query_row("SELECT caps_override FROM model_cap_overrides WHERE provider=? AND model=? LIMIT 1", params![provider,model], |r| r.get::<_,String>(0)).optional().db()?;
            Ok(raw.filter(|raw| !matches!(raw.trim(), ""|"{}"|"null")).map(|caps_override| ModelCapOverrideRow { provider:provider.to_owned(), model:model.to_owned(), caps_override:caps_override.trim().to_owned() }))
        })
    }

    pub fn all_model_cap_overrides(&self) -> Result<std::collections::HashMap<String, String>> {
        self.db().with(|conn| {
            let mut stmt = conn
                .prepare("SELECT provider,model,caps_override FROM model_cap_overrides")
                .db()?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .db()?;
            let mut out = std::collections::HashMap::new();
            for row in rows {
                let (provider, model, raw) = row.db()?;
                let raw = raw.trim();
                if !matches!(raw, "" | "{}" | "null") {
                    out.insert(format!("{provider}|{model}"), raw.to_owned());
                }
            }
            Ok(out)
        })
    }

    pub fn set_model_cap_override(&self, provider: &str, model: &str, raw: &str) -> Result<()> {
        if provider.is_empty() || model.is_empty() {
            return Err(crate::Error::BadRequest(
                "model caps override: provider and model are required".into(),
            ));
        }
        let raw = raw.trim();
        if matches!(raw, "" | "{}" | "null") {
            return self.delete_model_cap_override(provider, model);
        }
        self.db().with(|conn| {
            conn.execute("INSERT INTO model_cap_overrides (provider,model,caps_override,updated_at) VALUES (?,?,?,?) ON CONFLICT(provider,model) DO UPDATE SET caps_override=excluded.caps_override,updated_at=excluded.updated_at", params![provider,model,raw,super::now_utc()]).db()?;
            Ok(())
        })
    }

    pub fn delete_model_cap_override(&self, provider: &str, model: &str) -> Result<()> {
        if provider.is_empty() || model.is_empty() {
            return Err(crate::Error::BadRequest(
                "model caps override: provider and model are required".into(),
            ));
        }
        self.db().with(|conn| {
            conn.execute(
                "DELETE FROM model_cap_overrides WHERE provider=? AND model=?",
                params![provider, model],
            )
            .db()?;
            Ok(())
        })
    }
}
