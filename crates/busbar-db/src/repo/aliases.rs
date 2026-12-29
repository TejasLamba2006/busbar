use super::Repo;
use crate::{CachedSql, Result, SqlExt};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

fn parse_json_string(raw: String) -> String {
    serde_json::from_str::<String>(&raw).unwrap_or(raw)
}

impl Repo {
    /// Read one model alias, returning an empty string when absent.
    pub fn get_model_alias(&self, alias: &str) -> Result<String> {
        self.db().with(|conn| {
            let raw = conn
                .query_row_cached(
                    "SELECT value FROM kv WHERE scope='modelAliases' AND key=? LIMIT 1",
                    [alias],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .db()?;
            Ok(raw.map(parse_json_string).unwrap_or_default())
        })
    }

    /// Read all aliases as decoded string values.
    pub fn get_model_aliases(&self) -> Result<BTreeMap<String, String>> {
        self.db().with(|conn| {
            let mut stmt = conn
                .prepare("SELECT key, value FROM kv WHERE scope='modelAliases'")
                .db()?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .db()?;
            rows.map(|row| {
                let (key, value) = row.db()?;
                Ok((key, parse_json_string(value)))
            })
            .collect()
        })
    }

    /// Read custom model definitions, falling back to key-encoded identity fields.
    pub fn get_custom_models(&self) -> Result<Vec<CustomModel>> {
        self.db().with(|conn| {
            let mut stmt = conn
                .prepare("SELECT key, value FROM kv WHERE scope='customModels'")
                .db()?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .db()?;
            let mut out = Vec::new();
            for row in rows {
                let (key, raw) = row.db()?;
                let Ok(mut model) = serde_json::from_str::<CustomModel>(&raw) else {
                    continue;
                };
                if model.provider_alias.is_empty() || model.id.is_empty() {
                    let parts = key.split('|').collect::<Vec<_>>();
                    let parts = if parts.len() >= 2 {
                        parts
                    } else {
                        key.split('/').collect::<Vec<_>>()
                    };
                    if parts.len() >= 2 {
                        if model.provider_alias.is_empty() {
                            model.provider_alias = parts[0].to_owned();
                        }
                        if model.id.is_empty() {
                            model.id = parts[1].to_owned();
                        }
                        if model.model_type.is_empty() && parts.len() >= 3 {
                            model.model_type = parts[2].to_owned();
                        }
                    }
                }
                if !model.id.is_empty() && !model.provider_alias.is_empty() {
                    out.push(model);
                }
            }
            Ok(out)
        })
    }
}

/// User-declared model stored in the `customModels` key-value scope.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomModel {
    #[serde(default)]
    pub provider_alias: String,
    #[serde(default)]
    pub id: String,
    #[serde(default, rename = "type")]
    pub model_type: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_boolean_caps")]
    pub caps: Option<BTreeMap<String, bool>>,
    #[serde(default)]
    pub context_window: i64,
    #[serde(default)]
    pub max_output: i64,
    #[serde(default)]
    pub extra_body: Option<Value>,
    #[serde(default)]
    pub upstream_model_id: String,
    /// STT only: `gemini-live` sends the model over the Live API.
    #[serde(default)]
    pub transport: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn deserialize_boolean_caps<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<BTreeMap<String, bool>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    let Some(Value::Object(values)) = value else {
        return Ok(None);
    };
    let caps = values
        .into_iter()
        .filter_map(|(key, value)| value.as_bool().map(|flag| (key, flag)))
        .collect::<BTreeMap<_, _>>();
    Ok((!caps.is_empty()).then_some(caps))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn aliases_decode_json_string_and_preserve_plain_text() {
        let (_file, repo) = fixtures::repo().expect("repo");
        repo.db().with(|conn| {
            conn.execute("INSERT INTO kv(scope,key,value) VALUES('modelAliases','quoted','\"openai/gpt-4o\"'),('modelAliases','plain','provider/model')", []).db()?;
            Ok(())
        }).expect("seed aliases");
        assert_eq!(
            repo.get_model_alias("quoted").expect("alias"),
            "openai/gpt-4o"
        );
        assert_eq!(
            repo.get_model_alias("plain").expect("alias"),
            "provider/model"
        );
        assert_eq!(repo.get_model_alias("missing").expect("missing"), "");
    }

    #[test]
    fn custom_model_fallback_keeps_limits_when_caps_have_metadata() {
        let raw = r#"{"caps":{"vision":true,"thinkingFormat":"effort"},"contextWindow":1000000,"maxOutput":64000}"#;
        let model: CustomModel = serde_json::from_str(raw).expect("custom model");
        assert_eq!(model.context_window, 1_000_000);
        assert_eq!(model.max_output, 64_000);
        assert_eq!(
            model.caps.and_then(|caps| caps.get("vision").copied()),
            Some(true)
        );
    }
}
