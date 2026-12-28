use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Number, Value};

use super::Repo;
use crate::{Error, Result};

pub const EXTRA_BODY_PROVIDER: &str = "openrouter";
pub const EXTRA_BODY_MAX_BYTES: usize = 8 * 1024;
pub const EXTRA_BODY_ALLOWED_KEYS: &[&str] = &[
    "temperature",
    "top_p",
    "top_k",
    "min_p",
    "top_a",
    "repetition_penalty",
    "frequency_penalty",
    "presence_penalty",
    "seed",
    "stop",
    "logit_bias",
    "logprobs",
    "top_logprobs",
    "max_completion_tokens",
    "reasoning",
    "reasoning_effort",
];

fn canonical_provider(alias: &str) -> &str {
    match alias {
        "or" => EXTRA_BODY_PROVIDER,
        _ => alias,
    }
}

pub fn extra_body_provider_allowed(alias: &str) -> bool {
    canonical_provider(alias) == EXTRA_BODY_PROVIDER
}

fn invalid(key: &str, message: &str) -> Error {
    Error::BadRequest(format!("extraBody key not accepted: {key:?} {message}"))
}

pub fn parse_extra_body(raw: &[u8]) -> Result<Map<String, Value>> {
    if raw.len() > EXTRA_BODY_MAX_BYTES {
        return Err(Error::BadRequest(format!(
            "extraBody exceeds {EXTRA_BODY_MAX_BYTES} bytes"
        )));
    }
    let UniqueJson(value) = serde_json::from_slice(raw).map_err(|_| {
        Error::BadRequest(
            "extraBody is not valid JSON (duplicate keys or out-of-range number?)".into(),
        )
    })?;
    let Value::Object(object) = value else {
        return Err(Error::BadRequest("extraBody must be a JSON object".into()));
    };
    validate_extra_body(&object)?;
    Ok(object)
}

struct UniqueJson(Value);

impl<'de> Deserialize<'de> for UniqueJson {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct UniqueJsonVisitor;

        impl<'de> Visitor<'de> for UniqueJsonVisitor {
            type Value = UniqueJson;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("JSON value without duplicate object keys")
            }

            fn visit_bool<E>(self, value: bool) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::Bool(value)))
            }

            fn visit_i64<E>(self, value: i64) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::Number(value.into())))
            }

            fn visit_u64<E>(self, value: u64) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::Number(value.into())))
            }

            fn visit_f64<E>(self, value: f64) -> std::result::Result<Self::Value, E>
            where
                E: de::Error,
            {
                Number::from_f64(value)
                    .map(Value::Number)
                    .map(UniqueJson)
                    .ok_or_else(|| E::custom("non-finite JSON number"))
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::String(value.to_owned())))
            }

            fn visit_string<E>(self, value: String) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::String(value)))
            }

            fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }

            fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }

            fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut values = Vec::new();
                while let Some(value) = sequence.next_element::<UniqueJson>()? {
                    values.push(value.0);
                }
                Ok(UniqueJson(Value::Array(values)))
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut values = Map::new();
                let mut keys = HashSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !keys.insert(key.clone()) {
                        return Err(de::Error::custom(format!("duplicate object key {key:?}")));
                    }
                    values.insert(key, map.next_value::<UniqueJson>()?.0);
                }
                Ok(UniqueJson(Value::Object(values)))
            }
        }

        deserializer.deserialize_any(UniqueJsonVisitor)
    }
}

fn validate_extra_body(object: &Map<String, Value>) -> Result<()> {
    let mut keys = object.keys().collect::<Vec<_>>();
    keys.sort();
    for key in keys {
        let value = &object[key];
        if !EXTRA_BODY_ALLOWED_KEYS.contains(&key.as_str()) {
            return Err(invalid(
                key,
                &format!(
                    "is not allowed; allowed keys: {}",
                    EXTRA_BODY_ALLOWED_KEYS.join(", ")
                ),
            ));
        }
        let valid = match key.as_str() {
            "temperature" | "top_p" | "min_p" | "top_a" | "repetition_penalty"
            | "frequency_penalty" | "presence_penalty" => value.is_number() || value.is_null(),
            "top_k" | "seed" | "top_logprobs" | "max_completion_tokens" => {
                is_integer(value) || value.is_null()
            }
            "logprobs" => value.is_boolean() || value.is_null(),
            "stop" => {
                value.is_null()
                    || value.is_string()
                    || value
                        .as_array()
                        .is_some_and(|items| items.iter().all(Value::is_string))
            }
            "logit_bias" => {
                value.is_null()
                    || value
                        .as_object()
                        .is_some_and(|items| items.values().all(Value::is_number))
            }
            "reasoning_effort" => is_enum(
                value,
                &["max", "xhigh", "high", "medium", "low", "minimal", "none"],
            ),
            "reasoning" => validate_reasoning(value)?,
            _ => false,
        };
        if !valid {
            return Err(invalid(key, "has an invalid value"));
        }
    }
    if let Some(Value::Object(reasoning)) = object.get("reasoning")
        && is_set(reasoning.get("max_tokens"))
        && (is_set(reasoning.get("effort")) || is_set(object.get("reasoning_effort")))
    {
        return Err(invalid(
            "reasoning.max_tokens",
            "cannot be combined with reasoning.effort or reasoning_effort",
        ));
    }
    Ok(())
}

fn validate_reasoning(value: &Value) -> Result<bool> {
    let Some(object) = value.as_object() else {
        return Ok(value.is_null());
    };
    for (key, value) in object {
        let valid = match key.as_str() {
            "effort" => is_enum(
                value,
                &["max", "xhigh", "high", "medium", "low", "minimal", "none"],
            ),
            "summary" => is_enum(value, &["auto", "concise", "detailed"]),
            "context" => is_enum(value, &["auto", "all_turns", "current_turn"]),
            "mode" => is_enum(value, &["standard", "pro"]),
            "max_tokens" => is_integer(value) || value.is_null(),
            "enabled" | "exclude" => value.is_boolean() || value.is_null(),
            _ => {
                return Err(invalid(
                    &format!("reasoning.{key}"),
                    "is not allowed; allowed reasoning keys: effort, max_tokens, enabled, exclude, summary, context, mode",
                ));
            }
        };
        if !valid {
            return Err(invalid(&format!("reasoning.{key}"), "has an invalid value"));
        }
    }
    Ok(true)
}

fn is_enum(value: &Value, allowed: &[&str]) -> bool {
    value.is_null() || value.as_str().is_some_and(|s| allowed.contains(&s))
}

fn is_integer(value: &Value) -> bool {
    if value.is_null() {
        return true;
    }
    let Some(number) = value.as_number() else {
        return false;
    };
    number.as_i64().is_some()
        || number.as_u64().is_some()
        || number.as_f64().is_some_and(|value| value.fract() == 0.0)
}

fn is_set(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !value.is_null())
}

pub fn filter_extra_body(members: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (key, value) in members {
        if validate_extra_body(&Map::from_iter([(key.clone(), value.clone())])).is_ok() {
            out.insert(key.clone(), value.clone());
        }
    }
    if validate_extra_body(&out).is_err() {
        out.remove("reasoning");
        out.remove("reasoning_effort");
    }
    out
}

struct ExtraBodyIndex(HashMap<String, HashMap<String, Map<String, Value>>>);

#[derive(Default)]
pub(crate) struct ExtraBodyCache {
    generation: AtomicU64,
    index: Mutex<Option<(u64, ExtraBodyIndex)>>,
}

impl ExtraBodyCache {
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }
}

impl Repo {
    pub fn custom_model_extra_body(
        &self,
        provider: &str,
        model: &str,
    ) -> Option<Map<String, Value>> {
        let generation = self.extra_body_cache.generation.load(Ordering::Acquire);
        let mut cache = self.extra_body_cache.index.lock().ok()?;
        if cache
            .as_ref()
            .is_none_or(|(loaded, _)| *loaded != generation)
        {
            let models = self.get_custom_models().ok()?;
            let mut index = HashMap::new();
            for custom in models {
                let Some(Value::Object(body)) = custom.extra_body else {
                    continue;
                };
                let body = filter_extra_body(&body);
                if body.is_empty() || !extra_body_provider_allowed(&custom.provider_alias) {
                    continue;
                }
                index
                    .entry(canonical_provider(&custom.provider_alias).to_owned())
                    .or_insert_with(HashMap::new)
                    .insert(custom.id, body);
            }
            *cache = Some((generation, ExtraBodyIndex(index)));
        }
        cache.as_ref()?.1.0.get(provider)?.get(model).cloned()
    }

    pub fn invalidate_custom_model_extra_body(&self) {
        self.extra_body_cache.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn extra_body_parse_enforces_allowlist_types_and_size() {
        assert!(parse_extra_body(br#"{"top_p":0.5,"seed":5.0}"#).is_ok());
        assert!(parse_extra_body(br#"{"provider":{"order":["x"]}}"#).is_err());
        assert!(parse_extra_body(br#"{"reasoning":{"max_tokens":10,"effort":"low"}}"#).is_err());
        assert!(parse_extra_body(&vec![b' '; EXTRA_BODY_MAX_BYTES + 1]).is_err());
    }

    #[test]
    fn custom_model_extra_body_cache_rebuilds_after_kv_write() {
        let (_file, repo) = fixtures::repo().expect("fixture");
        repo.set_kv("customModels", "openrouter|vendor/m|llm", r#"{"providerAlias":"openrouter","id":"vendor/m","extraBody":{"top_k":4,"model":"replaced"}}"#).expect("save");
        assert_eq!(
            repo.custom_model_extra_body("openrouter", "vendor/m")
                .and_then(|body| body.get("top_k").cloned()),
            Some(Value::from(4))
        );
        assert!(
            repo.custom_model_extra_body("openrouter", "vendor/m")
                .is_some_and(|body| !body.contains_key("model"))
        );
        assert!(extra_body_provider_allowed("or"));
        assert!(!extra_body_provider_allowed("openai"));
    }
}
