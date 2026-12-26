//! Kiro tool-spec normalization (Go `translator/kiro_tools.go`). Kiro has no
//! OpenAI-style `tools` array: the catalogue travels on the last user turn as
//! `userInputMessageContext.tools`, each `{toolSpecification: {...}}`.

use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub(crate) const TOOL_NAME_MAX_LENGTH: usize = 64;
const TOOL_DESCRIPTION_MAX_LENGTH: usize = 10237;

/// Converts OpenAI (`{type, function:{name, description, parameters}}`) or
/// Claude (`{name, description, input_schema}`) tool definitions into Kiro
/// tool specifications.
pub(crate) fn normalize_tool_specs(tools: &[Value]) -> Vec<Value> {
    let mut specs = Vec::with_capacity(tools.len());
    let mut seen = HashSet::new();
    let mut used = HashSet::new();
    for (index, tool) in tools.iter().enumerate() {
        let Some(tool) = tool.as_object() else {
            continue;
        };
        let function = tool.get("function").and_then(Value::as_object);
        let text = |key: &str| -> Option<&str> {
            let own = function.and_then(|f| f.get(key)).and_then(Value::as_str);
            own.filter(|s| !s.is_empty())
                .or_else(|| tool.get(key).and_then(Value::as_str))
        };
        let raw_name = text("name").unwrap_or_default().trim();
        if raw_name.is_empty() || !seen.insert(raw_name.to_owned()) {
            continue;
        }
        let name = unique_tool_name(raw_name, index, &mut used);
        let description = text("description")
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("Tool: {raw_name}"), str::to_owned);
        let schema = function
            .and_then(|f| f.get("parameters"))
            .or_else(|| tool.get("parameters"))
            .or_else(|| tool.get("input_schema"))
            .and_then(Value::as_object);
        specs.push(json!({"toolSpecification": {
            "name": name,
            "description": trim_code_points(&description, TOOL_DESCRIPTION_MAX_LENGTH),
            "inputSchema": {"json": normalize_root_schema(schema)},
        }}));
    }
    specs
}

/// Sanitizes a tool name, then de-duplicates it with a numeric suffix that
/// stays inside the length budget.
pub(crate) fn unique_tool_name(raw: &str, index: usize, used: &mut HashSet<String>) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('_');
    let cleaned = if cleaned.is_empty() {
        format!("tool_{}", index + 1)
    } else {
        cleaned.to_owned()
    };
    let base = trim_code_points(&cleaned, TOOL_NAME_MAX_LENGTH);
    let mut candidate = base.to_owned();
    let mut suffix = 2;
    while used.contains(&candidate) {
        let tail = format!("_{suffix}");
        let limit = TOOL_NAME_MAX_LENGTH.saturating_sub(tail.len());
        // The sanitized base is ASCII, so byte slicing cannot split a rune.
        candidate = format!("{}{tail}", &base[..base.len().min(limit)]);
        suffix += 1;
    }
    used.insert(candidate.clone());
    candidate
}

/// Truncates to `limit` code points, never mid-rune.
fn trim_code_points(value: &str, limit: usize) -> &str {
    value
        .char_indices()
        .nth(limit)
        .map_or(value, |(end, _)| &value[..end])
}

/// Forces an object schema, drops `additionalProperties` anywhere and empty
/// `required` arrays, and keeps only declared, de-duplicated required names.
pub(crate) fn normalize_root_schema(schema: Option<&Map<String, Value>>) -> Value {
    let mut cleaned = match schema.map(|s| clean_schema(&Value::Object(s.clone()))) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    cleaned.insert("type".into(), json!("object"));
    if !cleaned.get("properties").is_some_and(Value::is_object) {
        cleaned.insert("properties".into(), json!({}));
    }
    if let Some(Value::Array(required)) = cleaned.get("required") {
        let props = cleaned.get("properties").and_then(Value::as_object);
        let mut seen = HashSet::new();
        let kept: Vec<Value> = required
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| props.is_some_and(|p| p.contains_key(*name)) && seen.insert(*name))
            .map(|name| json!(name))
            .collect();
        if kept.is_empty() {
            cleaned.remove("required");
        } else {
            cleaned.insert("required".into(), Value::Array(kept));
        }
    }
    Value::Object(cleaned)
}

fn clean_schema(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(clean_schema).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, child)| {
                    key.as_str() != "additionalProperties"
                        && !(key.as_str() == "required"
                            && child.as_array().is_some_and(Vec::is_empty))
                })
                .map(|(key, child)| (key.clone(), clean_schema(child)))
                .collect(),
        ),
        other => other.clone(),
    }
}
