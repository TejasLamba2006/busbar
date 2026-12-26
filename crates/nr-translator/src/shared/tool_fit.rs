//! Deterministic tool name fitting across declarations and request history.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

pub const MAX_TOOL_NAME_LENGTH: usize = 64;

/// Fits every tool name and reference into the upstream's supported name length.
pub fn fit_tool_names_for_provider(
    body: &[u8],
    provider: &str,
) -> (Vec<u8>, HashMap<String, String>) {
    const TOKENS: &[&str] = &[
        "\"tools\"",
        "\"functions\"",
        "\"tool_calls\"",
        "\"function_call\"",
        "\"tool_use\"",
        "\"functionCall\"",
        "\"functionResponse\"",
        "\"tool_choice\"",
    ];
    if body.is_empty()
        || !TOKENS.iter().any(|token| {
            body.windows(token.len())
                .any(|window| window == token.as_bytes())
        })
    {
        return (body.to_vec(), HashMap::new());
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return (body.to_vec(), HashMap::new());
    };
    let Some(root) = value.as_object_mut() else {
        return (body.to_vec(), HashMap::new());
    };
    let aliases = fit_names_in_map(root, provider);
    if aliases.is_empty() {
        return (body.to_vec(), aliases);
    }
    (
        serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec()),
        aliases,
    )
}

/// Fits tool names in-place; returns shortened-name to original-name mapping.
pub fn fit_names_in_map(
    request: &mut Map<String, Value>,
    provider: &str,
) -> HashMap<String, String> {
    let hash_names = uses_hash(provider);
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let mut existing = HashSet::new();
    gather_tool_names(request, hash_names, &mut names, &mut seen, &mut existing);
    if names.is_empty() {
        return HashMap::new();
    }
    let mut aliases = HashMap::new();
    let mut reverse = HashMap::new();
    for original in names {
        let mut alias = if hash_names {
            hash_alias(&original)
        } else {
            fitted_name(&original, &existing, &reverse)
        };
        if hash_names {
            if existing.contains(&alias) || reverse.contains_key(&alias) {
                alias = hash(&original);
            }
            let digest = hash(&original);
            let mut index = 1;
            while existing.contains(&alias) || reverse.contains_key(&alias) {
                let suffix = format!("_{index}");
                alias = format!(
                    "{}{}",
                    &digest[..digest.len().min(MAX_TOOL_NAME_LENGTH - suffix.len())],
                    suffix
                );
                index += 1;
            }
        }
        aliases.insert(original.clone(), alias.clone());
        reverse.insert(alias.clone(), original);
        existing.insert(alias);
    }
    replace_tool_names(request, &aliases);
    reverse
}

fn gather_tool_names(
    request: &Map<String, Value>,
    hash_names: bool,
    names: &mut Vec<String>,
    seen: &mut HashSet<String>,
    existing: &mut HashSet<String>,
) {
    fn record(
        name: &str,
        hash_names: bool,
        names: &mut Vec<String>,
        seen: &mut HashSet<String>,
        existing: &mut HashSet<String>,
    ) {
        if name.is_empty() {
            return;
        }
        if name.len() > MAX_TOOL_NAME_LENGTH || hash_names && !valid_name(name) {
            if seen.insert(name.to_owned()) {
                names.push(name.to_owned());
            }
        } else {
            existing.insert(name.to_owned());
        }
    }
    let mut visit = |value: &Value| {
        if let Some(name) = value.as_str() {
            record(name, hash_names, names, seen, existing);
        }
    };
    if let Some(tools) = request.get("tools").and_then(Value::as_array) {
        for tool in tools {
            visit(
                tool.get("toolSpec")
                    .and_then(|spec| spec.get("name"))
                    .unwrap_or(&Value::Null),
            );
            visit(tool.get("name").unwrap_or(&Value::Null));
            visit(tool.pointer("/function/name").unwrap_or(&Value::Null));
            if let Some(declarations) = tool.get("functionDeclarations").and_then(Value::as_array) {
                for declaration in declarations {
                    visit(declaration.get("name").unwrap_or(&Value::Null));
                }
            }
        }
    }
    if let Some(functions) = request.get("functions").and_then(Value::as_array) {
        for function in functions {
            visit(function.get("name").unwrap_or(&Value::Null));
        }
    }
    if let Some(messages) = request.get("messages").and_then(Value::as_array) {
        for message in messages {
            if matches!(
                message.get("role").and_then(Value::as_str),
                Some("function" | "tool")
            ) {
                visit(message.get("name").unwrap_or(&Value::Null));
            }
            if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    visit(call.pointer("/function/name").unwrap_or(&Value::Null));
                }
            }
            visit(
                message
                    .pointer("/function_call/name")
                    .unwrap_or(&Value::Null),
            );
            if let Some(blocks) = message.get("content").and_then(Value::as_array) {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        visit(block.get("name").unwrap_or(&Value::Null));
                    }
                }
            }
        }
    }
    if let Some(contents) = request.get("contents").and_then(Value::as_array) {
        for content in contents {
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for part in parts {
                    visit(part.pointer("/functionCall/name").unwrap_or(&Value::Null));
                    visit(
                        part.pointer("/functionResponse/name")
                            .unwrap_or(&Value::Null),
                    );
                }
            }
        }
    }
    if let Some(choice) = request.get("tool_choice") {
        visit(choice.get("name").unwrap_or(&Value::Null));
        visit(choice.pointer("/function/name").unwrap_or(&Value::Null));
    }
    if let Some(input) = request.get("input").and_then(Value::as_array) {
        for item in input {
            visit(item.get("name").unwrap_or(&Value::Null));
            visit(item.pointer("/function/name").unwrap_or(&Value::Null));
            if let Some(calls) = item.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    visit(call.pointer("/function/name").unwrap_or(&Value::Null));
                }
            }
            if let Some(content) = item.get("content").and_then(Value::as_array) {
                for block in content {
                    visit(block.get("name").unwrap_or(&Value::Null));
                    visit(block.pointer("/function/name").unwrap_or(&Value::Null));
                }
            }
        }
    }
}

fn replace_tool_names(request: &mut Map<String, Value>, aliases: &HashMap<String, String>) {
    fn replace(value: &mut Value, aliases: &HashMap<String, String>) {
        if let Some(name) = value.as_str()
            && let Some(alias) = aliases.get(name)
        {
            *value = Value::String(alias.clone());
        }
    }
    if let Some(tools) = request.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            if let Some(name) = tool.pointer_mut("/toolSpec/name") {
                replace(name, aliases);
            }
            if let Some(name) = tool.get_mut("name") {
                replace(name, aliases);
            }
            if let Some(name) = tool.pointer_mut("/function/name") {
                replace(name, aliases);
            }
            if let Some(declarations) = tool
                .get_mut("functionDeclarations")
                .and_then(Value::as_array_mut)
            {
                for declaration in declarations {
                    if let Some(name) = declaration.get_mut("name") {
                        replace(name, aliases);
                    }
                }
            }
        }
    }
    if let Some(functions) = request.get_mut("functions").and_then(Value::as_array_mut) {
        for function in functions {
            if let Some(name) = function.get_mut("name") {
                replace(name, aliases);
            }
        }
    }
    if let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(role, "function" | "tool")
                && let Some(name) = message.get_mut("name")
            {
                replace(name, aliases);
            }
            if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) {
                for call in calls {
                    if let Some(name) = call.pointer_mut("/function/name") {
                        replace(name, aliases);
                    }
                }
            }
            if let Some(name) = message.pointer_mut("/function_call/name") {
                replace(name, aliases);
            }
            if let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use")
                        && let Some(name) = block.get_mut("name")
                    {
                        replace(name, aliases);
                    }
                }
            }
        }
    }
    if let Some(contents) = request.get_mut("contents").and_then(Value::as_array_mut) {
        for content in contents {
            if let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) {
                for part in parts {
                    if let Some(name) = part.pointer_mut("/functionCall/name") {
                        replace(name, aliases);
                    }
                    if let Some(name) = part.pointer_mut("/functionResponse/name") {
                        replace(name, aliases);
                    }
                }
            }
        }
    }
    if let Some(choice) = request.get_mut("tool_choice") {
        if let Some(name) = choice.get_mut("name") {
            replace(name, aliases);
        }
        if let Some(name) = choice.pointer_mut("/function/name") {
            replace(name, aliases);
        }
    }
    if let Some(input) = request.get_mut("input").and_then(Value::as_array_mut) {
        for item in input {
            if let Some(name) = item.get_mut("name") {
                replace(name, aliases);
            }
            if let Some(name) = item.pointer_mut("/function/name") {
                replace(name, aliases);
            }
            if let Some(calls) = item.get_mut("tool_calls").and_then(Value::as_array_mut) {
                for call in calls {
                    if let Some(name) = call.pointer_mut("/function/name") {
                        replace(name, aliases);
                    }
                }
            }
            if let Some(content) = item.get_mut("content").and_then(Value::as_array_mut) {
                for block in content {
                    if let Some(name) = block.get_mut("name") {
                        replace(name, aliases);
                    }
                    if let Some(name) = block.pointer_mut("/function/name") {
                        replace(name, aliases);
                    }
                }
            }
        }
    }
}

fn valid_name(name: &str) -> bool {
    name.len() <= MAX_TOOL_NAME_LENGTH
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}
fn uses_hash(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "openai" | "azure" | "azure-openai" | "azure-ai"
    )
}
fn hash(name: &str) -> String {
    Sha256::digest(name.as_bytes())
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn hash_alias(name: &str) -> String {
    let safe: String = name
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                byte as char
            } else {
                '_'
            }
        })
        .take(MAX_TOOL_NAME_LENGTH - 13)
        .collect();
    format!("{safe}_{}", hash(name))
}
fn fitted_name(
    name: &str,
    existing: &HashSet<String>,
    aliases: &HashMap<String, String>,
) -> String {
    let mut index = 1;
    loop {
        let suffix = format!("_{index}");
        let prefix: String = name
            .chars()
            .take(MAX_TOOL_NAME_LENGTH - suffix.len())
            .collect();
        let candidate = format!("{prefix}{suffix}");
        if !existing.contains(&candidate) && !aliases.contains_key(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn aliases_declarations_and_references_with_stable_hash_format() {
        let long = "mcp__filesystem_server__search_and_replace_text_across_directory_tree";
        let mut request = json!({"tools":[{"name":long}],"messages":[{"role":"assistant","tool_calls":[{"function":{"name":long}}]}],"tool_choice":{"name":long}}).as_object().cloned().unwrap_or_default();
        let aliases = fit_names_in_map(&mut request, "deepseek");
        assert_eq!(aliases.len(), 1);
        let alias = aliases
            .keys()
            .next()
            .map(String::as_str)
            .unwrap_or_default();
        let value = Value::Object(request);
        assert_eq!(value["tools"][0]["name"], alias);
        assert_eq!(
            value["messages"][0]["tool_calls"][0]["function"]["name"],
            alias
        );
        let mut strict = json!({"tools":[{"function":{"name":"get weather"}}]})
            .as_object()
            .cloned()
            .unwrap_or_default();
        let strict_aliases = fit_names_in_map(&mut strict, "openai");
        assert_eq!(
            strict_aliases.values().next().map(String::as_str),
            Some("get weather")
        );
        assert!(
            strict_aliases
                .keys()
                .next()
                .is_some_and(|name| name.len() <= 64 && valid_name(name))
        );
    }

    #[test]
    fn strict_names_use_sha256_twelve_and_other_formats_are_also_fitted() {
        let invalid = json!({"tools":[{"function":{"name":"get weather"}}]}).to_string();
        let (strict_body, strict_map) = fit_tool_names_for_provider(invalid.as_bytes(), "openai");
        let strict_value: Value = serde_json::from_slice(&strict_body).unwrap_or(Value::Null);
        let strict_name = strict_value["tools"][0]["function"]["name"]
            .as_str()
            .unwrap_or_default();
        assert_eq!(
            strict_name,
            format!(
                "get_weather_{}",
                Sha256::digest(b"get weather")
                    .iter()
                    .take(6)
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            )
        );
        assert_eq!(
            strict_map.get(strict_name).map(String::as_str),
            Some("get weather")
        );

        let long = "mcp__gemini_server__call_a_super_long_function_name_that_exceeds_limits_123";
        let body = json!({"contents":[{"parts":[{"functionResponse":{"name":long}}]}]});
        let (fitted, names) = fit_tool_names_for_provider(body.to_string().as_bytes(), "deepseek");
        let fitted: Value = serde_json::from_slice(&fitted).unwrap_or(Value::Null);
        let response_name = fitted["contents"][0]["parts"][0]["functionResponse"]["name"]
            .as_str()
            .unwrap_or_default();
        assert!(response_name.len() <= MAX_TOOL_NAME_LENGTH);
        assert_eq!(names.get(response_name).map(String::as_str), Some(long));
    }
}
