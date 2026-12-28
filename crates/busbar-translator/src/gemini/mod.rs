//! Gemini-family wire translation.

mod kiro_content;
#[cfg(test)]
mod kiro_tests;
mod kiro_tools;
mod request;
mod response;
#[cfg(test)]
mod tests;

pub mod antigravity;
pub mod cli;
pub mod client;
pub mod kiro;
pub mod opencode;
pub mod parts;
mod provider_caps;
pub mod stores;
pub mod types;

pub use parts::ensure_openai_hydrogen_output_floor;
pub use provider_caps::{ProviderCaps, ProviderThinkingPlanner};
pub use request::{
    GeminiContext, ModelCaps, ThinkingPlan, ThinkingPlanner, TranslateOpenAIToGemini,
    extract_thought_sig,
};
pub use response::{
    GeminiStreamState, GeminiStreamTranslator, translate_gemini_chunk_to_openai,
    translate_gemini_response_to_openai,
};
pub use types::*;

/// Default thought signature used when assistant call arrives without signature.
pub const DEFAULT_THINKING_SIGNATURE: &str = include_str!("data/default_thinking_signature.txt");

use serde_json::Value;

/// Converts an OpenAI-compatible chat request into Gemini generateContent JSON.
pub fn translate_openai_to_gemini(
    body: &Value,
    context: &GeminiContext<'_>,
) -> busbar_core::Result<Value> {
    request::translate(body, context)
}

/// Adds Gemini safety settings unless request already specifies them.
pub fn apply_safety_settings(body: &mut Value) {
    if let Some(obj) = body.as_object_mut() {
        obj.entry("safetySettings").or_insert_with(|| Value::Array(vec![
            ("HARM_CATEGORY_HARASSMENT", "BLOCK_NONE"),
            ("HARM_CATEGORY_HATE_SPEECH", "BLOCK_NONE"),
            ("HARM_CATEGORY_SEXUALLY_EXPLICIT", "BLOCK_NONE"),
            ("HARM_CATEGORY_DANGEROUS_CONTENT", "BLOCK_NONE"),
        ].into_iter().map(|(category, threshold)| serde_json::json!({"category": category, "threshold": threshold})).collect()));
    }
}

/// Maps Gemini finish reasons onto OpenAI finish reasons.
pub fn finish_to_openai(reason: &str) -> &'static str {
    parts::finish_to_openai(reason)
}

/// Converts an OpenAI JSON response-format object into Gemini structured output settings.
pub fn response_format(format: &Value) -> Option<(String, Option<Value>)> {
    let kind = format.get("type")?.as_str()?;
    match kind {
        "json_object" => Some(("application/json".into(), None)),
        "json_schema" => {
            let Some(schema_value) = format.get("json_schema").filter(|v| !v.is_null()) else {
                return Some(("application/json".into(), None));
            };
            let Some(schema_value) = schema_value.get("schema").filter(|v| !v.is_null()) else {
                return Some(("application/json".into(), None));
            };
            let mut schema = schema_value.clone();
            lowercase_schema_types(&mut schema);
            Some(("application/json".into(), Some(schema)))
        }
        _ => None,
    }
}

fn lowercase_schema_types(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if key == "type" {
                    if let Some(s) = child.as_str() {
                        *child = Value::String(s.to_lowercase());
                    }
                } else {
                    lowercase_schema_types(child);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(lowercase_schema_types),
        _ => {}
    }
}
