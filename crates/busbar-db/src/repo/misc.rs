use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JailbreakModelConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub preset_id: String,
    #[serde(default)]
    pub api_key_id: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JailbreakDoc {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub prompt: String,
    #[serde(default)]
    pub gemini_safety: bool,
    #[serde(default)]
    pub keywords: Vec<Value>,
    #[serde(default)]
    pub excludes: Vec<Value>,
    #[serde(default)]
    pub position: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub order: i64,
    #[serde(default)]
    pub sync_origin: String,
    #[serde(default)]
    pub sync_path: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl JailbreakDoc {
    pub fn effective_enabled(&self) -> bool {
        self.enabled.unwrap_or(self.sync_origin.is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JailbreakKeyword {
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
}

pub fn normalize_jailbreak_keywords(input: &[JailbreakKeyword]) -> Result<Vec<JailbreakKeyword>> {
    if input.len() > 20 {
        return Err(crate::Error::BadRequest(
            "too many jailbreak keywords".into(),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for rule in input {
        let mut text = rule.text.trim().to_owned();
        if text.is_empty() || text.chars().count() > 200 {
            return Err(crate::Error::BadRequest(
                "invalid jailbreak keyword length".into(),
            ));
        }
        match rule.mode.as_str() {
            "" | "partial" => text = text.to_lowercase(),
            "regex" => {
                regex::RegexBuilder::new(&text)
                    .case_insensitive(true)
                    .build()
                    .map_err(|error| {
                        crate::Error::BadRequest(format!("invalid jailbreak regex: {error}"))
                    })?;
            }
            _ => {
                return Err(crate::Error::BadRequest(
                    "unknown jailbreak keyword mode".into(),
                ));
            }
        }
        if seen.insert(format!("{}\0{text}", rule.mode)) {
            out.push(JailbreakKeyword {
                text,
                mode: rule.mode.clone(),
            });
        }
    }
    Ok(out)
}

pub(super) fn keyword_matches(id: &str, rule: &JailbreakKeyword) -> bool {
    if id.is_empty() || rule.text.is_empty() {
        return false;
    }
    match rule.mode.as_str() {
        "partial" => id.to_lowercase().contains(&rule.text),
        "regex" => regex::RegexBuilder::new(&rule.text)
            .case_insensitive(true)
            .build()
            .is_ok_and(|regex| regex.is_match(id)),
        _ => {
            let id = id.to_lowercase();
            let needle = rule.text.to_lowercase();
            id.match_indices(&needle).any(|(start, _)| {
                let end = start + needle.len();
                let boundary = |byte: Option<u8>| {
                    byte.is_none_or(|byte| matches!(byte, b'/' | b'-' | b'_' | b':' | b'.' | b' '))
                };
                boundary(
                    start
                        .checked_sub(1)
                        .and_then(|index| id.as_bytes().get(index).copied()),
                ) && boundary(id.as_bytes().get(end).copied())
            })
        }
    }
}
