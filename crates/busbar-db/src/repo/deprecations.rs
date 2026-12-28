use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use super::{Repo, now_utc};
use crate::{Result, SqlExt};
use rusqlite::OptionalExtension;

const DEPRECATION_SCOPE: &str = "modelDeprecations";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDeprecation {
    pub provider: String,
    pub model: String,
    pub status: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub successor: String,
    #[serde(default)]
    pub detected_at: String,
    #[serde(default)]
    pub cooldown_until: String,
}

impl ModelDeprecation {
    pub fn is_active_cooldown(&self, now: chrono::DateTime<Utc>) -> bool {
        self.status == "cooldown"
            && chrono::DateTime::parse_from_rfc3339(&self.cooldown_until)
                .is_ok_and(|until| now < until.with_timezone(&Utc))
    }
}

pub fn deprecation_key(provider: &str, model: &str) -> String {
    format!("{}/{}", provider.to_lowercase(), model.to_lowercase())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelDeprecationNotFound;

impl std::fmt::Display for ModelDeprecationNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("model is not deprecated")
    }
}
impl std::error::Error for ModelDeprecationNotFound {}

impl Repo {
    pub fn record_model_deprecation(&self, dep: ModelDeprecation) -> Result<()> {
        if dep.provider.is_empty() || dep.model.is_empty() || dep.status.is_empty() {
            return Err(crate::Error::BadRequest(
                "record model deprecation: provider, model and status are required".into(),
            ));
        }
        let mut dep = dep;
        dep.provider = dep.provider.to_lowercase();
        dep.model = dep.model.to_lowercase();
        if dep.detected_at.is_empty() {
            dep.detected_at = now_utc();
        }
        if dep.status == "cooldown"
            && let Some(existing) = self
                .get_model_deprecation(&dep.provider, &dep.model)
                .ok()
                .flatten()
            && matches!(existing.status.as_str(), "gone" | "retired")
        {
            return Ok(());
        }
        let key = deprecation_key(&dep.provider, &dep.model);
        self.db().with(|conn| {
            conn.execute("INSERT INTO kv(scope,key,value) VALUES(?,?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value", rusqlite::params![DEPRECATION_SCOPE,key,serde_json::to_string(&dep)?]).db()?;
            Ok(())
        })
    }

    pub fn record_model_cooldown(&self, provider: &str, model: &str) -> Result<()> {
        let now = Utc::now();
        self.record_model_deprecation(ModelDeprecation {
            provider: provider.into(),
            model: model.into(),
            status: "cooldown".into(),
            detected_at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
            cooldown_until: (now + chrono::Duration::seconds(300))
                .to_rfc3339_opts(SecondsFormat::Secs, true),
            ..ModelDeprecation::default()
        })
    }

    pub fn get_model_deprecation(
        &self,
        provider: &str,
        model: &str,
    ) -> Result<Option<ModelDeprecation>> {
        let key = deprecation_key(provider, model);
        self.db().with(|conn| {
            let raw = conn
                .query_row(
                    "SELECT value FROM kv WHERE scope=? AND key=? LIMIT 1",
                    rusqlite::params![DEPRECATION_SCOPE, key],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .db()?;
            raw.map(|value| serde_json::from_str(&value).map_err(crate::Error::from))
                .transpose()
        })
    }

    pub fn list_model_deprecations(
        &self,
        provider: &str,
    ) -> Result<std::collections::BTreeMap<String, ModelDeprecation>> {
        self.db().with(|conn| {
            let mut stmt = conn
                .prepare("SELECT key,value FROM kv WHERE scope=? ORDER BY key")
                .db()?;
            let rows = stmt
                .query_map([DEPRECATION_SCOPE], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .db()?;
            let mut out = std::collections::BTreeMap::new();
            for row in rows {
                let (key, raw) = row.db()?;
                let Ok(dep) = serde_json::from_str::<ModelDeprecation>(&raw) else {
                    continue;
                };
                if !dep.provider.is_empty()
                    && !dep.model.is_empty()
                    && (provider.is_empty() || dep.provider == provider.to_lowercase())
                {
                    out.insert(key, dep);
                }
            }
            Ok(out)
        })
    }

    pub fn clear_model_deprecation(&self, provider: &str, model: &str) -> Result<()> {
        let key = deprecation_key(provider, model);
        self.db().with(|conn| {
            let raw = conn
                .query_row(
                    "SELECT value FROM kv WHERE scope=? AND key=? LIMIT 1",
                    rusqlite::params![DEPRECATION_SCOPE, key],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .db()?;
            if let Some(raw) = raw {
                if let Ok(dep) = serde_json::from_str::<ModelDeprecation>(&raw)
                    && dep.is_active_cooldown(Utc::now())
                {
                    return Ok(());
                }
                conn.execute(
                    "DELETE FROM kv WHERE scope=? AND key=?",
                    rusqlite::params![DEPRECATION_SCOPE, key],
                )
                .db()?;
            }
            Ok(())
        })
    }

    pub fn clear_model_deprecation_filing(
        &self,
        provider: &str,
        model: &str,
        dep: Option<&ModelDeprecation>,
    ) -> Result<()> {
        // Nothing recorded means nothing to retract (Go: a nil record).
        let Some(dep) = dep else {
            return Ok(());
        };
        if dep.is_active_cooldown(Utc::now()) {
            return Ok(());
        }
        let key = deprecation_key(provider, model);
        self.db().with(|conn| {
            conn.execute(
                "DELETE FROM kv WHERE scope=? AND key=?",
                rusqlite::params![DEPRECATION_SCOPE, key],
            )
            .db()?;
            Ok(())
        })
    }

    pub fn retain_live_models(
        &self,
        provider: &str,
        live: &std::collections::HashSet<String>,
    ) -> Result<usize> {
        let entries = self.list_model_deprecations(provider)?;
        let mut removed = 0;
        for dep in entries.values() {
            if !live.contains(&deprecation_key(provider, &dep.model))
                || (dep.status == "cooldown" && dep.is_active_cooldown(Utc::now()))
            {
                continue;
            }
            self.clear_model_deprecation(provider, &dep.model)?;
            removed += 1;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn deprecation_key_folds_case_so_one_model_is_one_row() {
        assert_eq!(
            deprecation_key("TokenHarbor", "MiMo-V2.5:Free"),
            "tokenharbor/mimo-v2.5:free"
        );
    }

    #[test]
    fn deprecations_upsert_casefold_and_active_cooldown_protection() {
        let (_file, repo) = fixtures::repo().expect("fixture");
        let gone = ModelDeprecation {
            provider: "deepseek".into(),
            model: "chat".into(),
            status: "gone".into(),
            message: "retired".into(),
            ..Default::default()
        };
        repo.record_model_deprecation(gone).expect("record");
        repo.record_model_cooldown("deepseek", "chat")
            .expect("cooldown attempt");
        let record = repo
            .get_model_deprecation("DEEPSEEK", "CHAT")
            .expect("get")
            .expect("persisted");
        assert_eq!(record.status, "gone");
        repo.record_model_cooldown("deepseek", "new-chat")
            .expect("new cooldown");
        let cooldown = repo
            .get_model_deprecation("deepseek", "new-chat")
            .expect("get")
            .expect("cooldown");
        assert!(cooldown.is_active_cooldown(Utc::now()));
        repo.clear_model_deprecation("deepseek", "new-chat")
            .expect("clear active");
        assert!(
            repo.get_model_deprecation("deepseek", "new-chat")
                .expect("still active")
                .is_some()
        );
        assert_eq!(repo.list_model_deprecations("").expect("list").len(), 2);
    }
}
