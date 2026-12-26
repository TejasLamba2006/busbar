//! Parsing and public wire shapes for native Gemini v1beta calls.

use serde::{Deserialize, Serialize};

/// Parse a v1beta path suffix into model id and whether it requests streaming.
pub fn path_action(suffix: &str) -> Option<(String, bool)> {
    let suffix = suffix.strip_prefix('/').unwrap_or(suffix);
    let suffix = suffix
        .strip_prefix("v1beta/")
        .or_else(|| suffix.strip_prefix("v1/"))
        .unwrap_or(suffix);
    let suffix = suffix.strip_prefix("models/").unwrap_or(suffix);
    let suffix = suffix.split_once('?').map_or(suffix, |(path, _)| path);
    let (model, action) = suffix.rsplit_once(':')?;
    if model.is_empty() {
        return None;
    }
    match action {
        "generateContent" => Some((model.to_owned(), false)),
        "streamGenerateContent" => Some((model.to_owned(), true)),
        _ => None,
    }
}

/// Native Gemini model-list response.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ModelListResponse {
    pub models: Vec<ModelListEntry>,
}

/// One model exposed to Gemini SDK clients.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelListEntry {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Go always emits both limits, 0 when unknown.
    #[serde(default)]
    pub input_token_limit: u32,
    #[serde(default)]
    pub output_token_limit: u32,
    pub supported_generation_methods: Vec<String>,
}

/// Build entry with same native actions advertised by Gemini endpoint.
pub fn model_entry(model_id: &str) -> Option<ModelListEntry> {
    if model_id.is_empty() {
        return None;
    }
    Some(ModelListEntry {
        name: format!("models/{model_id}"),
        display_name: Some(model_id.to_owned()),
        description: Some("Routed by 9router".into()),
        version: None,
        input_token_limit: 0,
        output_token_limit: 0,
        supported_generation_methods: vec![
            "generateContent".into(),
            "streamGenerateContent".into(),
        ],
    })
}
