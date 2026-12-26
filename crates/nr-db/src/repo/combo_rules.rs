use serde::{Deserialize, Serialize};

use super::Repo;
use crate::{Result, SqlExt};
use rusqlite::OptionalExtension;

pub const COMBO_RULE_COLUMN: &str = "matchRules";
pub const COMBO_RULE_MODE_GLOB: &str = "glob";
pub const COMBO_RULE_MODE_KEYWORD: &str = "keyword";
pub const COMBO_RULE_MODE_REGEX: &str = "regex";
pub const COMBO_RULE_EFFECT_INCLUDE: &str = "include";
pub const COMBO_RULE_EFFECT_EXCLUDE: &str = "exclude";
pub const COMBO_RULE_DEFAULT_MAX_MEMBERS: i64 = 20;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComboRule {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub pattern: String,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default = "default_effect")]
    pub effect: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_max_members")]
    pub max_members: i64,
    #[serde(default)]
    pub all_kinds: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<String>,
}

fn default_mode() -> String {
    COMBO_RULE_MODE_GLOB.into()
}
fn default_effect() -> String {
    COMBO_RULE_EFFECT_INCLUDE.into()
}
fn default_enabled() -> bool {
    true
}
fn default_max_members() -> i64 {
    COMBO_RULE_DEFAULT_MAX_MEMBERS
}

impl ComboRule {
    pub fn validate(&self) -> Result<()> {
        if self.pattern.trim().is_empty() {
            return Err(crate::Error::BadRequest("a rule needs a pattern".into()));
        }
        if self.pattern.starts_with(['!', '-']) {
            return Err(crate::Error::BadRequest(
                "a pattern may not start with ! or -; set effect to exclude instead".into(),
            ));
        }
        if !matches!(
            self.mode.as_str(),
            COMBO_RULE_MODE_GLOB | COMBO_RULE_MODE_KEYWORD | COMBO_RULE_MODE_REGEX
        ) {
            return Err(crate::Error::BadRequest(
                "mode must be glob, keyword, or regex".into(),
            ));
        }
        if !matches!(
            self.effect.as_str(),
            COMBO_RULE_EFFECT_INCLUDE | COMBO_RULE_EFFECT_EXCLUDE
        ) {
            return Err(crate::Error::BadRequest(
                "effect must be include or exclude".into(),
            ));
        }
        if self.max_members < 0 {
            return Err(crate::Error::BadRequest(
                "maxMembers may not be negative".into(),
            ));
        }
        if self.mode == COMBO_RULE_MODE_REGEX {
            let pattern = self.pattern.strip_prefix("re:").ok_or_else(|| {
                crate::Error::BadRequest("regex pattern must start with re:".into())
            })?;
            regex::Regex::new(pattern).map_err(|error| {
                crate::Error::BadRequest(format!("regex does not compile: {error}"))
            })?;
        }
        Ok(())
    }
}

pub fn parse_combo_rules(raw: &str) -> Result<Vec<ComboRule>> {
    let mut raw = raw.trim().to_owned();
    if matches!(raw.as_str(), "" | "[]" | "null") {
        return Ok(Vec::new());
    }
    for _ in 0..=3 {
        match serde_json::from_str::<Vec<ComboRule>>(&raw) {
            Ok(mut rules) => {
                for rule in &mut rules {
                    rule.id = rule.id.trim().to_owned();
                    rule.pattern = rule.pattern.trim().to_owned();
                    if rule.mode.is_empty() {
                        rule.mode = default_mode();
                    }
                    if rule.effect.is_empty() {
                        rule.effect = default_effect();
                    }
                    rule.validate()?;
                    rule.resolved.sort();
                    rule.resolved.dedup();
                    rule.excluded.sort();
                    rule.excluded.dedup();
                }
                return Ok(rules);
            }
            Err(error) => {
                if let Ok(inner) = serde_json::from_str::<String>(&raw) {
                    raw = inner;
                    continue;
                }
                return Err(crate::Error::BadRequest(format!(
                    "stored rules unreadable: {error}"
                )));
            }
        }
    }
    Err(crate::Error::BadRequest(
        "stored rules have excessive JSON encoding depth".into(),
    ))
}

pub fn encode_combo_rules(rules: &[ComboRule]) -> Result<String> {
    if rules.is_empty() {
        return Ok("[]".into());
    }
    for rule in rules {
        rule.validate()?;
    }
    serde_json::to_string(rules).map_err(Into::into)
}

pub fn combo_rules_present(raw: &str) -> bool {
    !matches!(raw.trim(), "" | "[]" | "null")
}

impl Repo {
    pub fn combo_ids_with_rules(&self) -> Result<Vec<String>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT id,matchRules FROM combos WHERE matchRules IS NOT NULL AND matchRules NOT IN ('','[]','null')").db()?;
            let rows = stmt.query_map([], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).db()?;
            let mut ids=Vec::new();
            for row in rows { let (id,raw)=row.db()?; if combo_rules_present(&raw) { ids.push(id); } }
            Ok(ids)
        })
    }

    pub fn get_combo_rules(&self, id: &str) -> Result<String> {
        self.db().with(|conn| {
            Ok(conn
                .query_row(
                    "SELECT matchRules FROM combos WHERE id=? LIMIT 1",
                    [id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .db()?
                .unwrap_or_default())
        })
    }

    pub fn set_combo_rules(&self, id: &str, raw: &str) -> Result<()> {
        self.db().with(|conn| {
            conn.execute("UPDATE combos SET matchRules=? WHERE id=?", [raw, id])
                .db()?;
            Ok(())
        })
    }

    pub fn reconcile_combo(
        &self,
        id: &str,
        reconcile: impl FnOnce(&[String], &[ComboRule]) -> Result<(Vec<String>, Vec<ComboRule>, bool)>,
    ) -> Result<bool> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT models,matchRules FROM combos WHERE id=? LIMIT 1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .db()?;
            let Some((models_raw, rules_raw)) = row else {
                tx.commit().db()?;
                return Ok(false);
            };
            let models = if models_raw.trim().is_empty() {
                Vec::new()
            } else {
                serde_json::from_str::<Vec<String>>(&models_raw)?
            };
            let rules = parse_combo_rules(&rules_raw)?;
            let (new_models, new_rules, changed) = reconcile(&models, &rules)?;
            if !changed {
                tx.commit().db()?;
                return Ok(false);
            }
            let encoded_models = serde_json::to_string(&new_models)?;
            let encoded_rules = encode_combo_rules(&new_rules)?;
            tx.execute(
                "UPDATE combos SET models=?,matchRules=?,updatedAt=? WHERE id=?",
                rusqlite::params![encoded_models, encoded_rules, super::now_utc(), id],
            )
            .db()?;
            tx.commit().db()?;
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn combo_rule_defaults_validation_and_storage_round_trip() {
        let (_file, repo) = fixtures::repo().expect("fixture");
        repo.create_combo("c", "combo", Some("fallback"), "[]", "", "")
            .expect("combo");
        repo.set_combo_rules("c", r#"[{"pattern":"openai/*"}]"#)
            .expect("save");
        let rules = parse_combo_rules(&repo.get_combo_rules("c").expect("read")).expect("parse");
        assert_eq!(rules[0].mode, COMBO_RULE_MODE_GLOB);
        assert_eq!(rules[0].effect, COMBO_RULE_EFFECT_INCLUDE);
        assert!(rules[0].enabled);
        assert_eq!(rules[0].max_members, COMBO_RULE_DEFAULT_MAX_MEMBERS);
        assert_eq!(repo.combo_ids_with_rules().expect("ids"), ["c"]);
        assert!(
            ComboRule {
                pattern: "re:[".into(),
                mode: COMBO_RULE_MODE_REGEX.into(),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }
}
