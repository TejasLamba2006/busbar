use super::{Obj, Repo, now_utc};
use crate::{Result, SqlExt};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Named model-routing combo row.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Combo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub models: String,
    #[serde(default)]
    pub strategy: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub match_rules: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub custom_prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_members: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Obj,
}

pub const MAX_COMBO_MEMBER_ATTEMPT_CAP: i64 = 10;
pub const DEFAULT_COMBO_MEMBER_ATTEMPT_CAP: i64 = 0;
pub const FALLBACK_CODES_COLUMN: &str = "fallbackStatusCodes";

pub fn split_wildcard_member(entry: &str) -> (&str, bool) {
    let entry = entry.trim();
    if entry == "*" {
        return ("", true);
    }
    let Some((provider, model)) = entry.split_once('/') else {
        return ("", false);
    };
    if provider.is_empty() || model != "*" || provider.contains('/') {
        return ("", false);
    }
    (provider, true)
}

pub fn clamp_combo_member_attempt_cap(cap: i64) -> i64 {
    cap.clamp(0, MAX_COMBO_MEMBER_ATTEMPT_CAP)
}

pub fn combo_member_attempt_cap_for(
    settings: Option<&crate::settings::SettingsData>,
    provider: &str,
) -> i64 {
    let Some(settings) = settings else {
        return 0;
    };
    let cap = settings
        .provider_overrides
        .get(provider)
        .and_then(|override_| override_.combo_member_attempt_cap)
        .unwrap_or(settings.combo_member_attempt_cap);
    clamp_combo_member_attempt_cap(cap)
}

impl Repo {
    fn combo_row_by_name(&self, name: &str) -> Result<Option<Combo>> {
        self.db().with(|c|            c.query_row("SELECT id,name,kind,models,'',COALESCE(matchRules,''),customPrompt,createdAt,updatedAt FROM combos WHERE name=? LIMIT 1",[name],|r|Ok(Combo{id:r.get(0)?,name:r.get(1)?,kind:r.get(2)?,models:r.get(3)?,strategy:r.get(4)?,match_rules:r.get(5)?,custom_prompt:r.get(6)?,auto_members:Vec::new(),created_at:r.get(7)?,updated_at:r.get(8)?,extra:Obj::new()})).optional().db())
    }
    /// Get combo by name.
    pub fn get_combo_by_name(&self, name: &str) -> Result<Option<Combo>> {
        Ok(self.combo_row_by_name(name)?.map(|c| self.resolve_combo(c)))
    }
    /// Go `GetComboByNameForRequest`: the strategy is resolved from the settings row the request
    /// already read, not from a read of its own.
    pub fn get_combo_by_name_for_request(
        &self,
        memo: &super::RequestMemo,
        name: &str,
    ) -> Result<Option<Combo>> {
        let Some(combo) = self.combo_row_by_name(name)? else {
            return Ok(None);
        };
        let settings = self.settings_for_request(memo);
        Ok(Some(
            Self::resolve_combos_with(vec![combo], settings.as_deref()).remove(0),
        ))
    }
    /// Get combo by ID.
    pub fn get_combo_by_id(&self, id: &str) -> Result<Option<Combo>> {
        let combo = self.db().with(|c|            c.query_row("SELECT id,name,kind,models,'',COALESCE(matchRules,''),customPrompt,createdAt,updatedAt FROM combos WHERE id=? LIMIT 1",[id],|r|Ok(Combo{id:r.get(0)?,name:r.get(1)?,kind:r.get(2)?,models:r.get(3)?,strategy:r.get(4)?,match_rules:r.get(5)?,custom_prompt:r.get(6)?,auto_members:Vec::new(),created_at:r.get(7)?,updated_at:r.get(8)?,extra:Obj::new()})).optional().db())?;
        Ok(combo.map(|c| self.resolve_combo(c)))
    }
    /// List combos by creation timestamp.
    pub fn get_combos(&self) -> Result<Vec<Combo>> {
        let combos = self.db().with(|c|{let mut s=c.prepare("SELECT id,name,kind,models,'',COALESCE(matchRules,''),customPrompt,createdAt,updatedAt FROM combos ORDER BY createdAt ASC").db()?;let rows=s.query_map([],|r|Ok(Combo{id:r.get(0)?,name:r.get(1)?,kind:r.get(2)?,models:r.get(3)?,strategy:r.get(4)?,match_rules:r.get(5)?,custom_prompt:r.get(6)?,auto_members:Vec::new(),created_at:r.get(7)?,updated_at:r.get(8)?,extra:Obj::new()})).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})?;
        Ok(self.resolve_combos(combos))
    }
    /// Go resolveComboStrategy: per-combo settings override, then global default, then "fallback".
    /// The legacy `combos.strategy` column is never read (Node/Go databases do not have it).
    pub(crate) fn resolve_combos(&self, combos: Vec<Combo>) -> Vec<Combo> {
        if combos.is_empty() {
            return combos;
        }
        let settings = crate::settings::get_settings(self.db()).ok();
        Self::resolve_combos_with(combos, settings.as_ref())
    }
    fn resolve_combos_with(
        mut combos: Vec<Combo>,
        settings: Option<&crate::settings::SettingsData>,
    ) -> Vec<Combo> {
        for combo in &mut combos {
            combo.strategy = settings
                .and_then(|s| {
                    s.combo_strategies
                        .get(&combo.name)
                        .map(|c| c.strategy.as_str())
                        .filter(|v| !v.is_empty())
                        .or(Some(s.combo_strategy.as_str()).filter(|v| !v.is_empty()))
                })
                .unwrap_or("fallback")
                .to_owned();
            // Rules default to "[]"; Go omits matchRules until a combo has any.
            if combo.match_rules.trim() == "[]" {
                combo.match_rules.clear();
            }
        }
        combos
    }
    pub(crate) fn resolve_combo(&self, combo: Combo) -> Combo {
        self.resolve_combos(vec![combo]).remove(0)
    }
    /// Insert or replace combo row fields.
    pub fn save_combo(
        &self,
        id: &str,
        name: &str,
        kind: Option<&str>,
        models: &str,
        custom_prompt: &str,
    ) -> Result<()> {
        let now = now_utc();
        let kind = kind.filter(|kind| !kind.is_empty());
        self.db().with(|c|{c.execute("INSERT INTO combos (id,name,kind,models,customPrompt,createdAt,updatedAt) VALUES (?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name,kind=excluded.kind,models=excluded.models,customPrompt=excluded.customPrompt,updatedAt=excluded.updatedAt",params![id,name,kind,models,custom_prompt,now,now]).db()?;Ok(())})
    }
    /// Parse combo models as JSON array of strings or objects.
    pub fn parse_combo_models(raw: &str) -> Result<Vec<Value>> {
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_str(raw).map_err(Into::into)
    }
    /// Create combo routing row.
    pub fn create_combo(
        &self,
        id: &str,
        name: &str,
        kind: Option<&str>,
        models: &str,
        custom_prompt: &str,
        strategy: &str,
    ) -> Result<()> {
        let now = now_utc();
        let kind = kind.filter(|kind| !kind.is_empty());
        self.db().with(|c|{c.execute("INSERT INTO combos (id,name,kind,models,customPrompt,createdAt,updatedAt) VALUES (?,?,?,?,?,?,?)",params![id,name,kind,models,custom_prompt,now,now]).db()?;if !strategy.is_empty(){let _=c.execute("UPDATE combos SET strategy=? WHERE id=?",params![strategy,id]);}Ok(())})
    }
    /// Update existing combo routing row.
    pub fn update_combo(
        &self,
        id: &str,
        name: &str,
        kind: Option<&str>,
        models: &str,
        custom_prompt: &str,
        strategy: &str,
    ) -> Result<()> {
        let previous_name = self.get_combo_by_id(id)?.map(|combo| combo.name);
        // Busbar writes NULL for a combo without a kind and tells it from "" nowhere, so never store "".
        let kind = kind.filter(|kind| !kind.is_empty());
        let now = now_utc();
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            tx.execute(
                "UPDATE combos SET name=?,kind=?,models=?,customPrompt=?,updatedAt=? WHERE id=?",
                params![name, kind, models, custom_prompt, now, id],
            )
            .db()?;
            if previous_name.as_deref().is_some_and(|previous_name| previous_name != name) {
                let previous_name = previous_name.as_deref().unwrap_or_default();
                if let Some(mut variant) = tx.query_row("SELECT value FROM kv WHERE scope='variant' AND key=?", [previous_name], |row| row.get::<_, String>(0)).optional().db()?.and_then(|raw| serde_json::from_str::<super::JailbreakVariant>(&raw).ok()) {
                    variant.name = name.into();
                    tx.execute("DELETE FROM kv WHERE scope='variant' AND key=?", [&previous_name]).db()?;
                    tx.execute("INSERT INTO kv(scope,key,value) VALUES('variant',?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value", params![name,serde_json::to_string(&variant)?]).db()?;
                }
            }
            if !strategy.is_empty() {
                let _ = tx.execute(
                    "UPDATE combos SET strategy=? WHERE id=?",
                    params![strategy, id],
                );
            }
            tx.commit().db()
        })
    }
    pub fn combo_fallback_status_codes_by_name(&self, name: &str) -> Result<String> {
        self.db().with(|conn| {
            conn.query_row(
                "SELECT fallbackStatusCodes FROM combos WHERE name=? LIMIT 1",
                [name],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .db()
            .map(Option::unwrap_or_default)
        })
    }

    pub fn set_combo_fallback_codes(&self, id: &str, raw: &str) -> Result<()> {
        self.db().with(|conn| {
            conn.execute(
                "UPDATE combos SET fallbackStatusCodes=? WHERE id=?",
                params![raw, id],
            )
            .db()?;
            Ok(())
        })
    }

    /// Delete combo by ID.
    pub fn delete_combo(&self, id: &str) -> Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let mut stmt = tx
                .prepare("SELECT key,value FROM kv WHERE scope='variant'")
                .db()?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .db()?;
            let variants = rows.collect::<rusqlite::Result<Vec<_>>>().db()?;
            drop(stmt);
            for (name, raw) in variants {
                if let Ok(variant) = serde_json::from_str::<super::JailbreakVariant>(&raw)
                    && variant.combo_id == id
                {
                    tx.execute("DELETE FROM kv WHERE scope='variant' AND key=?", [name])
                        .db()?;
                }
            }
            tx.execute("DELETE FROM combos WHERE id=?", [id]).db()?;
            tx.commit().db()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;
    use crate::settings::{ProviderOverrides, SettingsData};

    #[test]
    fn member_attempt_cap_obeys_provider_override_and_global_ceiling() {
        let mut settings = SettingsData {
            combo_member_attempt_cap: 4,
            ..Default::default()
        };
        assert_eq!(combo_member_attempt_cap_for(Some(&settings), "groq"), 4);
        settings.provider_overrides.insert(
            "groq".into(),
            ProviderOverrides {
                combo_member_attempt_cap: Some(0),
                ..Default::default()
            },
        );
        assert_eq!(combo_member_attempt_cap_for(Some(&settings), "groq"), 0);
        assert_eq!(combo_member_attempt_cap_for(None, "groq"), 0);
        assert_eq!(
            clamp_combo_member_attempt_cap(99),
            MAX_COMBO_MEMBER_ATTEMPT_CAP
        );
    }

    #[test]
    fn a_combo_without_kind_stores_null_like_busbar() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        repo.create_combo("c", "combo", Some(""), "[]", "", "fallback").expect("create");
        repo.save_combo("s", "saved", Some(""), "[]", "").expect("save");
        repo.update_combo("c", "combo", Some(""), "[]", "", "fallback").expect("update");
        repo.update_dashboard_combo("s", "saved", "", "[]", "", "").expect("dashboard update");
        let kinds = repo
            .db()
            .with(|conn| {
                let mut statement = conn.prepare("SELECT kind FROM combos ORDER BY id").db()?;
                let rows = statement.query_map([], |row| row.get::<_, Option<String>>(0)).db()?;
                rows.collect::<rusqlite::Result<Vec<_>>>().db()
            })
            .expect("kinds");
        assert_eq!(kinds, [None, None]);
    }

    #[test]
    fn fallback_codes_round_trip_and_unknown_combo_is_empty() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        assert_eq!(
            repo.combo_fallback_status_codes_by_name("missing")
                .expect("missing combo"),
            ""
        );
        repo.create_combo("c", "combo", None, "[]", "", "fallback")
            .expect("create");
        repo.set_combo_fallback_codes("c", "[429,503]")
            .expect("set codes");
        assert_eq!(
            repo.combo_fallback_status_codes_by_name("combo")
                .expect("read codes"),
            "[429,503]"
        );
    }
}
