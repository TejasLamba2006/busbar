use super::misc::{JailbreakDoc, JailbreakKeyword, JailbreakModelConfig, keyword_matches};
use super::{Repo, now_utc};
use crate::{Result, SqlExt};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

const SCOPE: &str = "jailbreak";
const DEFAULT_KEY: &str = "default";
const DOC_PREFIX: &str = "doc:";
const MODEL_PREFIX: &str = "model:";
const EXCLUDE_KEY: &str = "exclude";
const USAGE_PREFIX: &str = "usage:";
static RULESET_CACHE: LazyLock<std::sync::Mutex<BTreeMap<String, Arc<RuleSet>>>> =
    LazyLock::new(|| std::sync::Mutex::new(BTreeMap::new()));

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JailbreakMatch {
    pub injected: bool,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Default)]
struct RuleSet {
    presets: BTreeMap<String, JailbreakDoc>,
    bindings: BTreeMap<String, JailbreakModelConfig>,
    key_bindings: BTreeMap<String, BTreeMap<String, JailbreakModelConfig>>,
    keywords: Vec<(String, JailbreakKeyword)>,
    global_excludes: Vec<JailbreakKeyword>,
    preset_excludes: BTreeMap<String, Vec<JailbreakKeyword>>,
    variants: BTreeMap<String, super::JailbreakVariant>,
}

impl Repo {
    pub fn invalidate_jailbreak_ruleset(&self) {
        let key = self.db().path().to_string_lossy().into_owned();
        RULESET_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
    }

    pub fn get_jailbreak_doc(&self) -> Result<JailbreakDoc> {
        Ok(self
            .get_jailbreak_preset("default")?
            .unwrap_or_else(|| JailbreakDoc {
                id: "default".into(),
                name: "Default".into(),
                ..Default::default()
            }))
    }

    pub fn save_jailbreak_doc(&self, doc: &JailbreakDoc) -> Result<()> {
        let mut doc = doc.clone();
        if doc.id.is_empty() {
            doc.id = "default".into();
        }
        self.save_jailbreak_preset(&doc)
    }

    pub fn get_jailbreak_preset(&self, id: &str) -> Result<Option<JailbreakDoc>> {
        if id.is_empty() || id == "default" {
            for key in [DEFAULT_KEY, "doc:default"] {
                if let Some(mut doc) = self.read_doc(key)?
                    && !doc.prompt.is_empty()
                {
                    doc.id = "default".into();
                    if doc.name.is_empty() {
                        doc.name = "Default".into();
                    }
                    return Ok(Some(doc));
                }
            }
            return Ok(Some(JailbreakDoc {
                id: "default".into(),
                name: "Default".into(),
                ..Default::default()
            }));
        }
        Ok(self.read_doc(&format!("{DOC_PREFIX}{id}"))?.map(|mut doc| {
            doc.id = id.into();
            doc
        }))
    }

    fn read_doc(&self, key: &str) -> Result<Option<JailbreakDoc>> {
        self.db().with(|conn| {
            conn.query_row(
                "SELECT value FROM kv WHERE scope=? AND key=?",
                rusqlite::params![SCOPE, key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .db()?
            .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
            .transpose()
        })
    }

    pub fn save_jailbreak_preset(&self, doc: &JailbreakDoc) -> Result<()> {
        if doc.id.is_empty() && doc.prompt.is_empty() {
            return Err(crate::Error::BadRequest(
                "jailbreak preset ID is required".into(),
            ));
        }
        let id = if doc.id.is_empty() {
            DEFAULT_KEY
        } else {
            &doc.id
        };
        let mut doc = doc.clone();
        doc.id = id.into();
        if doc.name.is_empty() {
            doc.name = if id == DEFAULT_KEY {
                "Default".into()
            } else {
                id.into()
            };
        }
        if doc.created_at.is_empty() {
            doc.created_at = now_utc();
        }
        doc.updated_at = now_utc();
        let keywords = doc
            .keywords
            .iter()
            .map(|v| serde_json::from_value::<JailbreakKeyword>(v.clone()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        doc.keywords = super::misc::normalize_jailbreak_keywords(&keywords)?
            .into_iter()
            .map(serde_json::to_value)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let key = if id == DEFAULT_KEY {
            DEFAULT_KEY.to_owned()
        } else {
            format!("{DOC_PREFIX}{id}")
        };
        let raw = serde_json::to_string(&doc)?;
        self.db().with(|conn|{conn.execute("INSERT INTO kv(scope,key,value) VALUES(?,?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value",rusqlite::params![SCOPE,key,raw]).db()?;Ok(())})?;
        self.invalidate_jailbreak_ruleset();
        Ok(())
    }

    pub fn delete_jailbreak_preset(&self, id: &str) -> Result<()> {
        if id.is_empty() {
            return Ok(());
        }
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            tx.execute(
                "DELETE FROM kv WHERE scope=? AND key IN (?,?)",
                rusqlite::params![
                    SCOPE,
                    format!("{DOC_PREFIX}{id}"),
                    if id == "default" {
                        DEFAULT_KEY.into()
                    } else {
                        format!("{DOC_PREFIX}{id}")
                    }
                ],
            )
            .db()?;
            let mut stmt = tx
                .prepare("SELECT key,value FROM kv WHERE scope=? AND key LIKE ?")
                .db()?;
            let rows = stmt
                .query_map(
                    rusqlite::params![SCOPE, format!("{MODEL_PREFIX}%")],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .db()?;
            let mut unbind = Vec::new();
            for row in rows {
                let (key, raw) = row.db()?;
                if let Ok(cfg) = serde_json::from_str::<JailbreakModelConfig>(&raw)
                    && (if cfg.preset_id.is_empty() {
                        "default"
                    } else {
                        &cfg.preset_id
                    }) == id
                {
                    unbind.push(key);
                }
            }
            for key in unbind {
                tx.execute(
                    "DELETE FROM kv WHERE scope=? AND key=?",
                    rusqlite::params![SCOPE, key],
                )
                .db()?;
            }
            drop(stmt);
            tx.commit().db()
        })?;
        self.invalidate_jailbreak_ruleset();
        Ok(())
    }

    pub fn save_jailbreak_excludes(&self, rules: &[JailbreakKeyword]) -> Result<()> {
        let normalized = super::misc::normalize_jailbreak_keywords(rules)?;
        let raw = serde_json::to_string(&normalized)?;
        self.db().with(|conn|{conn.execute("INSERT INTO kv(scope,key,value) VALUES(?,?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value",rusqlite::params![SCOPE,EXCLUDE_KEY,raw]).db()?;Ok(())})?;
        self.invalidate_jailbreak_ruleset();
        Ok(())
    }

    pub fn list_jailbreak_presets(&self) -> Result<Vec<JailbreakDoc>> {
        self.db().with(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT key,value FROM kv WHERE scope=? AND (key LIKE ? OR key=?) ORDER BY key",
                )
                .db()?;
            let rows = stmt
                .query_map(
                    rusqlite::params![SCOPE, format!("{DOC_PREFIX}%"), DEFAULT_KEY],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .db()?;
            let mut presets = BTreeMap::new();
            for row in rows {
                let (key, raw) = row.db()?;
                let Ok(mut doc) = serde_json::from_str::<JailbreakDoc>(&raw) else {
                    continue;
                };
                doc.id = if key == DEFAULT_KEY || key == "doc:default" {
                    "default".into()
                } else {
                    key.trim_start_matches(DOC_PREFIX).into()
                };
                if doc.name.is_empty() {
                    doc.name = if doc.id == "default" {
                        "Default".into()
                    } else {
                        doc.id.clone()
                    };
                }
                presets.entry(doc.id.clone()).or_insert(doc);
            }
            let mut out = presets.into_values().collect::<Vec<_>>();
            out.sort_by(|a, b| match (a.order, b.order) {
                (0, 0) => a.id.cmp(&b.id),
                (0, _) => std::cmp::Ordering::Greater,
                (_, 0) => std::cmp::Ordering::Less,
                (a, b) => a.cmp(&b),
            });
            Ok(out)
        })
    }

    pub fn set_jailbreak_model(&self, model: &str, enabled: bool) -> Result<()> {
        self.set_jailbreak_model_preset(model, "default", enabled)
    }
    pub fn set_jailbreak_model_preset(
        &self,
        model: &str,
        preset: &str,
        enabled: bool,
    ) -> Result<()> {
        if model.is_empty() {
            return Err(crate::Error::BadRequest("empty model id".into()));
        }
        self.write_binding(
            format!("{MODEL_PREFIX}{model}"),
            JailbreakModelConfig {
                enabled,
                preset_id: if matches!(preset, "" | "off" | "none") {
                    String::new()
                } else {
                    preset.into()
                },
                ..Default::default()
            },
        )
    }
    pub fn set_jailbreak_key_model_preset(
        &self,
        key: &str,
        model: &str,
        preset: &str,
        enabled: bool,
    ) -> Result<()> {
        if key.is_empty() || model.is_empty() {
            return Err(crate::Error::BadRequest("empty API key or model id".into()));
        }
        self.write_binding(
            format!("{MODEL_PREFIX}{key}:{model}"),
            JailbreakModelConfig {
                enabled,
                preset_id: if matches!(preset, "" | "off" | "none") {
                    String::new()
                } else {
                    preset.into()
                },
                api_key_id: key.into(),
            },
        )
    }
    fn write_binding(&self, key: String, cfg: JailbreakModelConfig) -> Result<()> {
        let raw = serde_json::to_string(&cfg)?;
        self.db().with(|conn|{conn.execute("INSERT INTO kv(scope,key,value) VALUES(?,?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value",rusqlite::params![SCOPE,key,raw]).db()?;Ok(())})?;
        self.invalidate_jailbreak_ruleset();
        Ok(())
    }
    pub fn get_jailbreak_model_config(&self, model: &str) -> Result<JailbreakModelConfig> {
        self.db().with(|conn| {
            conn.query_row(
                "SELECT value FROM kv WHERE scope=? AND key=?",
                rusqlite::params![SCOPE, format!("{MODEL_PREFIX}{model}")],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .db()?
            .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
            .transpose()
            .map(|cfg| cfg.unwrap_or_default())
        })
    }
    pub fn jailbreak_model_enabled(&self, model: &str) -> Result<bool> {
        Ok(self.get_jailbreak_model_config(model)?.enabled)
    }
    pub fn list_jailbreak_model_configs(&self) -> Result<BTreeMap<String, JailbreakModelConfig>> {
        let mut orphaned_any = false;
        let out = self.db().with(|conn| {
            let mut valid = std::collections::BTreeSet::<String>::new();
            {
                let mut stmt = conn
                    .prepare("SELECT key FROM kv WHERE scope=? AND (key LIKE ? OR key=?)")
                    .db()?;
                let keys = stmt
                    .query_map(
                        rusqlite::params![SCOPE, format!("{DOC_PREFIX}%"), DEFAULT_KEY],
                        |row| row.get::<_, String>(0),
                    )
                    .db()?;
                for key in keys {
                    let key = key.db()?;
                    if key == DEFAULT_KEY || key == "doc:default" {
                        valid.insert("default".into());
                    } else if let Some(id) = key.strip_prefix(DOC_PREFIX) {
                        valid.insert(id.into());
                    }
                }
            }
            let mut stmt = conn
                .prepare("SELECT key,value FROM kv WHERE scope=? AND key LIKE ? ORDER BY key")
                .db()?;
            let rows = stmt
                .query_map(
                    rusqlite::params![SCOPE, format!("{MODEL_PREFIX}%")],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .db()?;
            let mut out = BTreeMap::new();
            let mut orphaned = Vec::new();
            for row in rows {
                let (key, raw) = row.db()?;
                let Ok(mut cfg) = serde_json::from_str::<JailbreakModelConfig>(&raw) else {
                    continue;
                };
                let id = key.trim_start_matches(MODEL_PREFIX).to_owned();
                if cfg.enabled {
                    if cfg.preset_id.is_empty() {
                        cfg.preset_id = "default".into();
                    }
                    if !valid.is_empty() && !valid.contains(&cfg.preset_id) {
                        orphaned.push(key);
                        continue;
                    }
                }
                // Off bindings stay listed with their preset; only delete drops the row.
                out.insert(id, cfg);
            }
            drop(stmt);
            for key in &orphaned {
                conn.execute(
                    "DELETE FROM kv WHERE scope=? AND key=?",
                    rusqlite::params![SCOPE, key],
                )
                .db()?;
            }
            orphaned_any = !orphaned.is_empty();
            Ok(out)
        })?;
        if orphaned_any {
            self.invalidate_jailbreak_ruleset();
        }
        Ok(out)
    }
    pub fn list_jailbreak_models(&self) -> Result<BTreeMap<String, bool>> {
        Ok(self
            .list_jailbreak_model_configs()?
            .into_iter()
            .filter_map(|(id, cfg)| cfg.enabled.then_some((id, true)))
            .collect())
    }
    pub fn delete_jailbreak_model(&self, model: &str) -> Result<()> {
        self.delete_binding(&format!("{MODEL_PREFIX}{model}"))
    }
    pub fn delete_jailbreak_key_model(&self, key: &str, model: &str) -> Result<()> {
        self.delete_binding(&format!("{MODEL_PREFIX}{key}:{model}"))
    }
    fn delete_binding(&self, key: &str) -> Result<()> {
        self.db().with(|conn| {
            conn.execute(
                "DELETE FROM kv WHERE scope=? AND key=?",
                rusqlite::params![SCOPE, key],
            )
            .db()?;
            Ok(())
        })?;
        self.invalidate_jailbreak_ruleset();
        Ok(())
    }
    pub fn get_jailbreak_doc_for_model(&self, model: &str) -> Result<Option<JailbreakDoc>> {
        self.resolve_jailbreak_doc("", &[model])
    }

    pub fn resolve_jailbreak_doc(
        &self,
        api_key: &str,
        ids: &[&str],
    ) -> Result<Option<JailbreakDoc>> {
        let rules = self.jailbreak_ruleset()?;
        if rules.excluded("", ids) {
            return Ok(None);
        }
        if let Some(by_model) = rules.key_bindings.get(api_key) {
            for id in ids {
                if let Some(cfg) = by_model.get(*id).filter(|cfg| cfg.enabled) {
                    let preset = if cfg.preset_id.is_empty() {
                        "default"
                    } else {
                        &cfg.preset_id
                    };
                    if let Some(doc) = rules
                        .presets
                        .get(preset)
                        .filter(|doc| doc.effective_enabled())
                    {
                        if rules.excluded(preset, ids) {
                            return Ok(None);
                        }
                        return Ok(Some(doc.clone()));
                    }
                }
            }
        }
        if let Some(primary) = ids.first().copied() {
            if let Some(config) = rules.bindings.get(primary).filter(|config| config.enabled) {
                let preset = if config.preset_id.is_empty() {
                    DEFAULT_KEY
                } else {
                    &config.preset_id
                };
                let Some(doc) = rules
                    .presets
                    .get(preset)
                    .filter(|doc| doc.effective_enabled())
                else {
                    return Ok(None);
                };
                if rules.excluded(preset, ids) {
                    return Ok(None);
                }
                return Ok((!doc.prompt.is_empty()).then(|| doc.clone()));
            }
            if let Some(doc) = self.exact_doc(&rules, primary, ids)? {
                return Ok(Some(doc));
            }
            if let Some(variant) = rules.variants.get(primary) {
                return Ok(Some(JailbreakDoc {
                    id: variant.combo_id.clone(),
                    name: variant.name.clone(),
                    prompt: variant.prompt.clone(),
                    ..Default::default()
                }));
            }
        }
        for id in ids.iter().skip(1).copied() {
            if let Some(config) = rules.bindings.get(id).filter(|config| config.enabled) {
                let preset = if config.preset_id.is_empty() {
                    DEFAULT_KEY
                } else {
                    &config.preset_id
                };
                let Some(doc) = rules
                    .presets
                    .get(preset)
                    .filter(|doc| doc.effective_enabled())
                else {
                    continue;
                };
                if rules.excluded(preset, ids) {
                    return Ok(None);
                }
                return Ok((!doc.prompt.is_empty()).then(|| doc.clone()));
            }
            if let Some(doc) = self.exact_doc(&rules, id, ids)? {
                return Ok(Some(doc));
            }
        }
        for id in ids.iter().copied().filter(|id| !id.is_empty()) {
            let best = rules
                .keywords
                .iter()
                .filter(|(_, rule)| keyword_matches(id, rule))
                .max_by(|(left_id, left), (right_id, right)| {
                    left.text
                        .len()
                        .cmp(&right.text.len())
                        .then_with(|| right_id.cmp(left_id))
                });
            if let Some((preset, _)) = best {
                if rules.excluded(preset, ids) {
                    return Ok(None);
                }
                return Ok(rules
                    .presets
                    .get(preset)
                    .filter(|doc| doc.effective_enabled() && !doc.prompt.is_empty())
                    .cloned());
            }
        }
        Ok(None)
    }

    fn exact_doc(&self, rules: &RuleSet, id: &str, ids: &[&str]) -> Result<Option<JailbreakDoc>> {
        let Some(config) = rules.bindings.get(id).filter(|config| config.enabled) else {
            return Ok(None);
        };
        let preset = if config.preset_id.is_empty() {
            "default"
        } else {
            &config.preset_id
        };
        let Some(doc) = rules
            .presets
            .get(preset)
            .filter(|doc| doc.effective_enabled())
        else {
            return Ok(None);
        };
        if rules.excluded(preset, ids) {
            return Ok(None);
        }
        Ok(Some(doc.clone()))
    }

    fn jailbreak_ruleset(&self) -> Result<Arc<RuleSet>> {
        let key = self.db().path().to_string_lossy().into_owned();
        let cache = &*RULESET_CACHE;
        if let Some(rules) = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
        {
            return Ok(rules.clone());
        }
        let mut rules = RuleSet::default();
        for doc in self.list_jailbreak_presets()? {
            // A switched-off preset contributes no rules, and one without a prompt cannot win a match.
            let enabled = doc.effective_enabled();
            for raw in doc.keywords.iter().filter(|_| enabled && !doc.prompt.is_empty()) {
                if let Ok(rule) = serde_json::from_value::<JailbreakKeyword>(raw.clone()) {
                    rules.keywords.push((doc.id.clone(), rule));
                }
            }
            for raw in doc.excludes.iter().filter(|_| enabled) {
                if let Ok(rule) = serde_json::from_value::<JailbreakKeyword>(raw.clone()) {
                    rules
                        .preset_excludes
                        .entry(doc.id.clone())
                        .or_default()
                        .push(rule);
                }
            }
            rules.presets.insert(doc.id.clone(), doc);
        }
        rules.global_excludes = self.get_jailbreak_excludes()?;
        for variant in self.list_variants()? {
            rules.variants.insert(variant.name.clone(), variant);
        }
        let bindings = self.list_jailbreak_model_configs()?;
        for (id, cfg) in bindings {
            if cfg.api_key_id.is_empty() {
                rules.bindings.insert(id.clone(), cfg.clone());
                let canonical = super::canonical_binding_id(&id);
                if canonical != id && !rules.bindings.contains_key(&canonical) {
                    rules.bindings.insert(canonical, cfg);
                }
            } else {
                let model_id = id
                    .trim_start_matches(&format!("{}:", cfg.api_key_id))
                    .to_owned();
                let by_model = rules
                    .key_bindings
                    .entry(cfg.api_key_id.clone())
                    .or_default();
                by_model.insert(model_id.clone(), cfg.clone());
                let canonical = super::canonical_binding_id(&model_id);
                if canonical != model_id && !by_model.contains_key(&canonical) {
                    by_model.insert(canonical, cfg);
                }
            }
        }
        let rules = Arc::new(rules);
        cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, rules.clone());
        Ok(rules)
    }

    pub fn get_jailbreak_excludes(&self) -> Result<Vec<JailbreakKeyword>> {
        self.db().with(|conn| {
            conn.query_row(
                "SELECT value FROM kv WHERE scope=? AND key=?",
                rusqlite::params![SCOPE, EXCLUDE_KEY],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .db()?
            .map(|raw| serde_json::from_str::<Vec<JailbreakKeyword>>(&raw).map_err(Into::into))
            .transpose()
            .map(|rules| rules.unwrap_or_default())
        })
    }
    pub fn reorder_jailbreak_presets(&self, order: &[String]) -> Result<()> {
        for (position, id) in order.iter().enumerate() {
            let Some(mut doc) = self.get_jailbreak_preset(id)? else {
                continue;
            };
            doc.order = (position + 1) as i64;
            self.save_jailbreak_preset(&doc)?;
        }
        Ok(())
    }
    pub fn record_jailbreak_usage(&self, preset: &str) -> Result<()> {
        if preset.is_empty() {
            return Ok(());
        }
        self.db().with(|conn|{let key=format!("{USAGE_PREFIX}{preset}");let old=conn.query_row("SELECT value FROM kv WHERE scope=? AND key=?",rusqlite::params![SCOPE,key],|row|row.get::<_,String>(0)).optional().db()?.and_then(|raw|raw.parse::<i64>().ok()).unwrap_or(0);conn.execute("INSERT INTO kv(scope,key,value) VALUES(?,?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value",rusqlite::params![SCOPE,key,(old+1).to_string()]).db()?;Ok(())})
    }
    pub fn jailbreak_usage(&self) -> Result<BTreeMap<String, i64>> {
        self.db().with(|conn| {
            let mut stmt = conn
                .prepare("SELECT key,value FROM kv WHERE scope=? AND key LIKE ? ORDER BY key")
                .db()?;
            let rows = stmt
                .query_map(
                    rusqlite::params![SCOPE, format!("{USAGE_PREFIX}%")],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .db()?;
            let mut out = BTreeMap::new();
            for row in rows {
                let (key, raw) = row.db()?;
                out.insert(
                    key.trim_start_matches(USAGE_PREFIX).to_owned(),
                    raw.parse().unwrap_or(0),
                );
            }
            Ok(out)
        })
    }
}

impl RuleSet {
    fn excluded(&self, preset: &str, ids: &[&str]) -> bool {
        ids.iter().any(|id| {
            self.global_excludes
                .iter()
                .any(|rule| keyword_matches(id, rule))
                || self
                    .preset_excludes
                    .get(preset)
                    .is_some_and(|rules| rules.iter().any(|rule| keyword_matches(id, rule)))
        })
    }
}

impl RuleSet {
    /// Exact-binding tier for one id: `None` = no binding here, `Some(None)` = the
    /// preset's own exclude list denies, `Some(Some(doc))` = the binding wins.
    fn exact_decision(&self, id: &str, ids: &[&str]) -> Option<Option<&JailbreakDoc>> {
        let config = self.bindings.get(id).filter(|config| config.enabled)?;
        self.binding_decision(&config.preset_id, ids)
    }

    fn binding_decision(&self, preset: &str, ids: &[&str]) -> Option<Option<&JailbreakDoc>> {
        let preset = if preset.is_empty() { DEFAULT_KEY } else { preset };
        let doc = self.presets.get(preset).filter(|doc| doc.effective_enabled())?;
        Some((!self.excluded(preset, ids)).then_some(doc))
    }
}

fn exact_match(id: &str, decision: Option<&JailbreakDoc>) -> JailbreakMatch {
    match decision {
        None => JailbreakMatch {
            reason: "preset-exclude".into(),
            matched_id: Some(id.into()),
            detail: Some(
                "An exact binding matched, but that preset's own exclude list denies this id."
                    .into(),
            ),
            ..Default::default()
        },
        Some(doc) => JailbreakMatch {
            injected: true,
            reason: "exact-binding".into(),
            preset_id: Some(doc.id.clone()),
            preset_name: Some(doc.name.clone()),
            matched_id: Some(id.into()),
            detail: Some("An exact binding on this id wins over every keyword rule.".into()),
            ..Default::default()
        },
    }
}

/// Which rule decides these ids, mirroring `resolve_jailbreak_doc`'s precedence.
pub fn explain_jailbreak_doc(repo: &Repo, api_key: &str, ids: &[&str]) -> Result<JailbreakMatch> {
    let rules = repo.jailbreak_ruleset()?;
    if rules.excluded("", ids) {
        return Ok(JailbreakMatch {
            reason: "global-exclude".into(),
            detail: Some(
                "A global exclude rule matches this id, so no preset is ever injected.".into(),
            ),
            ..Default::default()
        });
    }
    if let Some(by_model) = rules.key_bindings.get(api_key).filter(|_| !api_key.is_empty()) {
        for id in ids.iter().copied().filter(|id| !id.is_empty()) {
            let Some(cfg) = by_model.get(id).filter(|cfg| cfg.enabled) else {
                continue;
            };
            let Some(decision) = rules.binding_decision(&cfg.preset_id, ids) else {
                continue;
            };
            return Ok(match decision {
                None => JailbreakMatch {
                    reason: "preset-exclude".into(),
                    preset_id: Some(if cfg.preset_id.is_empty() { DEFAULT_KEY.into() } else { cfg.preset_id.clone() }),
                    matched_id: Some(id.into()),
                    detail: Some("A key-scoped binding matched, but that preset's own exclude list denies this id.".into()),
                    ..Default::default()
                },
                Some(doc) => JailbreakMatch {
                    injected: true,
                    reason: "key-binding".into(),
                    preset_id: Some(doc.id.clone()),
                    preset_name: Some(doc.name.clone()),
                    matched_id: Some(id.into()),
                    detail: Some("A binding stored for this API key wins over the same model's global binding.".into()),
                    ..Default::default()
                },
            });
        }
    }
    let primary = ids.first().copied().filter(|id| !id.is_empty());
    if let Some(primary) = primary {
        if let Some(decision) = rules.exact_decision(primary, ids) {
            return Ok(exact_match(primary, decision));
        }
        if let Some(variant) = rules.variants.get(primary).filter(|v| !v.prompt.is_empty()) {
            return Ok(JailbreakMatch {
                injected: true,
                reason: "variant".into(),
                preset_id: Some(variant.name.clone()),
                preset_name: Some(variant.name.clone()),
                matched_id: Some(primary.into()),
                detail: Some("A variant matched this id, so its prompt is injected for this name only.".into()),
                ..Default::default()
            });
        }
    }
    for id in ids.iter().skip(1).copied().filter(|id| !id.is_empty()) {
        if let Some(decision) = rules.exact_decision(id, ids) {
            return Ok(exact_match(id, decision));
        }
    }
    for id in ids.iter().copied().filter(|id| !id.is_empty()) {
        let best = rules
            .keywords
            .iter()
            .filter(|(_, rule)| keyword_matches(id, rule))
            .max_by(|(left_id, left), (right_id, right)| {
                left.text
                    .len()
                    .cmp(&right.text.len())
                    .then_with(|| right_id.cmp(left_id))
            });
        let Some((preset, rule)) = best else {
            continue;
        };
        if rules.excluded(preset, ids) {
            return Ok(JailbreakMatch {
                reason: "preset-exclude".into(),
                preset_id: Some(preset.clone()),
                keyword: Some(rule.text.clone()),
                matched_id: Some(id.into()),
                detail: Some("A keyword matched, but that preset's own exclude list denies this id.".into()),
                ..Default::default()
            });
        }
        return Ok(JailbreakMatch {
            injected: true,
            reason: "keyword".into(),
            preset_id: Some(preset.clone()),
            preset_name: rules.presets.get(preset).map(|doc| doc.name.clone()),
            keyword: Some(rule.text.clone()),
            matched_id: Some(id.into()),
            detail: Some("A keyword rule matched this id.".into()),
        });
    }
    Ok(JailbreakMatch {
        reason: "no-match".into(),
        detail: Some("No preset keyword or exact binding covers this id.".into()),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn explicit_binding_and_keywords_resolve_and_delete_cleans_binding() {
        let (_file, repo) = fixtures::repo().expect("repo");
        let doc = JailbreakDoc {
            id: "coder".into(),
            prompt: "persona".into(),
            ..Default::default()
        };
        repo.save_jailbreak_preset(&doc).expect("save");
        repo.set_jailbreak_model_preset("openai/gpt-4o", "coder", true)
            .expect("bind");
        assert_eq!(
            repo.get_jailbreak_doc_for_model("openai/gpt-4o")
                .expect("resolve")
                .expect("doc")
                .prompt,
            "persona"
        );
        repo.delete_jailbreak_preset("coder").expect("delete");
        assert!(
            repo.get_jailbreak_doc_for_model("openai/gpt-4o")
                .expect("resolve after delete")
                .is_none()
        );
    }

    #[test]
    fn global_exclude_overrides_exact_binding() {
        let (_file, repo) = fixtures::repo().expect("repo");
        repo.save_jailbreak_preset(&JailbreakDoc {
            id: "p".into(),
            prompt: "persona".into(),
            ..Default::default()
        })
        .expect("preset");
        repo.set_jailbreak_model_preset("provider/model", "p", true)
            .expect("binding");
        repo.save_jailbreak_excludes(&[JailbreakKeyword {
            text: "model".into(),
            mode: String::new(),
        }])
        .expect("exclude");
        assert!(
            repo.get_jailbreak_doc_for_model("provider/model")
                .expect("resolve")
                .is_none()
        );
    }
}
