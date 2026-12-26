//! Provider-independent tool schema cleanup for rejecting unsupported constraints.

use regex::Regex;
use serde_json::Value;

/// Removes unsupported regex lookarounds, malformed patterns, uniqueItems and agent isolation.
pub fn normalize_tool_schemas(provider: &str, tools: &[Value]) -> (Vec<Value>, usize) {
    if provider == "anthropic" || tools.is_empty() {
        return (tools.to_vec(), 0);
    }
    let mut removed = 0;
    let mut normalized = tools.to_vec();
    for tool in &mut normalized {
        if let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut) {
            let is_agent = function.get("name").and_then(Value::as_str) == Some("Agent");
            if let Some(parameters) = function.get_mut("parameters") {
                strip_patterns(parameters, &mut removed);
                if is_agent {
                    strip_isolation(parameters, &mut removed);
                }
            }
        } else if tool.get("name").and_then(Value::as_str) == Some("Agent") {
            if let Some(schema) = tool.get_mut("input_schema") {
                strip_isolation(schema, &mut removed);
            }
        } else if let Some(parameters) = tool.get_mut("parameters") {
            // Responses-shaped tools never pass the chat branch above: only uniqueItems is
            // stripped there, the chat shape keeps it.
            strip_unique_items(parameters, &mut removed);
        }
    }
    (normalized, removed)
}

fn strip_patterns(node: &mut Value, removed: &mut usize) {
    match node {
        Value::Object(object) => {
            if object
                .get("pattern")
                .and_then(Value::as_str)
                .is_some_and(|pattern| !valid_regex(pattern))
            {
                object.remove("pattern");
                *removed += 1;
            }
            for (key, child) in object.iter_mut() {
                if key == "properties" {
                    if let Some(properties) = child.as_object_mut() {
                        for schema in properties.values_mut() {
                            strip_patterns(schema, removed);
                        }
                    }
                } else {
                    strip_patterns(child, removed);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_patterns(item, removed);
            }
        }
        _ => {}
    }
}

fn strip_unique_items(node: &mut Value, removed: &mut usize) {
    match node {
        Value::Object(object) => {
            if object.remove("uniqueItems").is_some() {
                *removed += 1;
            }
            for (key, child) in object.iter_mut() {
                if key == "properties" {
                    if let Some(properties) = child.as_object_mut() {
                        for schema in properties.values_mut() {
                            strip_unique_items(schema, removed);
                        }
                    }
                } else {
                    strip_unique_items(child, removed);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                strip_unique_items(child, removed);
            }
        }
        _ => {}
    }
}

fn strip_isolation(schema: &mut Value, removed: &mut usize) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    if properties.remove("isolation").is_some() {
        *removed += 1;
        if properties.is_empty() {
            object.remove("properties");
        }
        if let Some(required) = object.get_mut("required").and_then(Value::as_array_mut) {
            let old = required.len();
            required.retain(|entry| entry.as_str() != Some("isolation"));
            *removed += old - required.len();
            if required.is_empty() {
                object.remove("required");
            }
        }
    }
}

fn valid_regex(pattern: &str) -> bool {
    !["(?=", "(?!", "(?<=", "(?<!"]
        .iter()
        .any(|token| pattern.contains(token))
        && Regex::new(pattern).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn strips_patterns_unique_items_and_agent_isolation_recursively() {
        let tools = vec![
            json!({"type":"function","function":{"name":"Agent","parameters":{"type":"object","properties":{"query":{"type":"string","pattern":"(?=x)"},"bad":{"type":"string","pattern":"["},"isolation":{"type":"string"}},"required":["query","isolation"]}}}),
        ];
        let (cleaned, removed) = normalize_tool_schemas("openai", &tools);
        assert_eq!(removed, 4);
        assert!(
            cleaned[0]
                .pointer("/function/parameters/properties/query/pattern")
                .is_none()
        );
        assert!(
            cleaned[0]
                .pointer("/function/parameters/properties/bad/pattern")
                .is_none()
        );
        assert!(
            cleaned[0]
                .pointer("/function/parameters/properties/isolation")
                .is_none()
        );
        assert_eq!(
            cleaned[0]["function"]["parameters"]["required"],
            json!(["query"])
        );
        let response_tools =
            vec![json!({"parameters":{"uniqueItems":true,"items":{"uniqueItems":true}}})];
        let (response_clean, count) = normalize_tool_schemas("codex", &response_tools);
        assert_eq!(count, 2);
        assert!(
            response_clean[0]
                .pointer("/parameters/uniqueItems")
                .is_none()
        );
    }
}
