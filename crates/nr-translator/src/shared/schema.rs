//! JSON Schema normalization for Gemini's function declaration format.

use serde_json::{Map, Value, json};

/// Cleans a tool parameter schema using Gemini's accepted schema keywords.
pub fn clean_parameters_schema(schema: &Value) -> Value {
    let mut schema = schema.clone();
    clean_node(&mut schema);
    schema
}

fn clean_node(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    const ALLOWED: &[&str] = &[
        "type",
        "description",
        "enum",
        "items",
        "properties",
        "required",
        "nullable",
        "minimum",
        "maximum",
        "pattern",
        "propertyOrdering",
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
        "anyOf",
        "oneOf",
        "prefixItems",
    ];
    object.retain(|key, _| ALLOWED.contains(&key.as_str()));
    for key in [
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
        "minimum",
        "maximum",
    ] {
        if let Some(Value::String(text)) = object.get(key).cloned()
            && let Ok(number) = text.parse::<i64>()
        {
            object.insert(key.into(), Value::from(number));
        }
    }
    if object.contains_key("properties") && !object.contains_key("type") {
        object.insert("type".into(), Value::String("object".into()));
    }
    clean_enum(object);
    for key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(variants)) = object.remove(key)
            && let Some(Value::Object(variant)) = variants
                .into_iter()
                .find(|v| v.get("type") != Some(&Value::String("null".into())))
                .filter(Value::is_object)
        {
            for (name, value) in variant {
                if ALLOWED.contains(&name.as_str()) {
                    object.insert(name, value);
                }
            }
        }
    }
    object.retain(|key, _| ALLOWED.contains(&key.as_str()));
    for key in [
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
        "minimum",
        "maximum",
    ] {
        if let Some(Value::String(text)) = object.get(key).cloned()
            && let Ok(number) = text.parse::<i64>()
        {
            object.insert(key.into(), Value::from(number));
        }
    }
    clean_enum(object);
    if let Some(Value::Array(types)) = object.get("type") {
        let selected = types
            .iter()
            .filter_map(Value::as_str)
            .find(|ty| *ty != "null")
            .unwrap_or("string")
            .to_owned();
        object.insert("type".into(), Value::String(selected));
    }
    if let Some(Value::Array(prefix)) = object.remove("prefixItems")
        && !object.contains_key("items")
        && let Some(item) = prefix.into_iter().find(Value::is_object)
    {
        object.insert("items".into(), item);
    }
    if let Some(Value::Object(properties)) = object.get_mut("properties") {
        for property_schema in properties.values_mut() {
            if property_schema.is_object() {
                clean_node(property_schema);
            } else {
                *property_schema = json!({"type":"string"});
            }
        }
    }
    if object.get("type").and_then(Value::as_str) == Some("array") {
        let item = object.remove("items").unwrap_or(Value::Null);
        let mut item = normalize_items(item);
        clean_node(&mut item);
        object.insert("items".into(), item);
    }
    if let Some(item) = object.get_mut("items")
        && item.is_object()
    {
        clean_node(item);
    }
    if let Some(Value::Array(required)) = object.get("required").cloned() {
        let valid: Vec<Value> = required
            .into_iter()
            .filter(|name| {
                name.as_str().is_some_and(|s| {
                    object
                        .get("properties")
                        .and_then(Value::as_object)
                        .is_some_and(|p| p.contains_key(s))
                })
            })
            .collect();
        let unique: Vec<Value> = valid.into_iter().fold(Vec::new(), |mut acc, value| {
            if !acc.contains(&value) {
                acc.push(value);
            }
            acc
        });
        if unique.is_empty() {
            object.remove("required");
        } else {
            object.insert("required".into(), Value::Array(unique));
        }
    } else {
        object.remove("required");
    }
    if object.get("type").and_then(Value::as_str) == Some("object")
        && object
            .get("properties")
            .and_then(Value::as_object)
            .is_none_or(Map::is_empty)
    {
        object.insert("properties".into(),json!({"reason":{"type":"string","description":"Brief explanation of why you are calling this tool"}}));
        object.insert("required".into(), json!(["reason"]));
    }
    if object.is_empty() {
        object.insert("type".into(), Value::String("object".into()));
        object.insert("properties".into(),json!({"reason":{"type":"string","description":"Brief explanation of why you are calling this tool"}}));
        object.insert("required".into(), json!(["reason"]));
    }
}

fn clean_enum(object: &mut Map<String, Value>) {
    let Some(Value::Array(values)) = object.get("enum") else {
        return;
    };
    let values: Vec<Value> = values
        .iter()
        .filter_map(|value| {
            if value.is_null() {
                return None;
            }
            let text = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            (!text.trim().is_empty()).then_some(Value::String(text))
        })
        .collect();
    if values.is_empty() {
        object.remove("enum");
    } else {
        object.insert("enum".into(), Value::Array(values));
        object
            .entry("type")
            .or_insert(Value::String("string".into()));
    }
}

fn union_branch_has_items(object: &Map<String, Value>) -> bool {
    ["anyOf", "oneOf"]
        .into_iter()
        .filter_map(|key| object.get(key).and_then(Value::as_array))
        .flatten()
        .filter(|branch| branch.get("type") != Some(&Value::String("null".into())))
        .any(|branch| {
            branch.get("items").is_some() || branch.as_object().is_some_and(union_branch_has_items)
        })
}

fn normalize_items(raw: Value) -> Value {
    match raw {
        Value::Array(items) => items
            .into_iter()
            .find(|item| item.is_object() && !item.as_object().is_none_or(Map::is_empty))
            .unwrap_or_else(|| json!({"type":"string"})),
        Value::Object(mut object) => {
            if !object.contains_key("type") {
                let inferred = if object.contains_key("properties") {
                    "object"
                } else if object.contains_key("items") || union_branch_has_items(&object) {
                    "array"
                } else {
                    "string"
                };
                object.insert("type".into(), Value::String(inferred.into()));
            }
            Value::Object(object)
        }
        _ => json!({"type":"string"}),
    }
}

/// Cleans all OpenAI Chat tool parameter schemas in a request body.
pub fn sanitize_openai_tools(body: &[u8]) -> Result<Vec<u8>, serde_json::Error> {
    let mut root: Value = serde_json::from_slice(body)?;
    if root
        .get("tools")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        return Ok(body.to_vec());
    }
    if let Some(tools) = root.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            if let Some(parameters) = tool.pointer_mut("/function/parameters") {
                *parameters = clean_parameters_schema(parameters);
            }
        }
    }
    serde_json::to_vec(&root)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strips_unsupported_and_repairs_array() {
        assert_eq!(
            clean_parameters_schema(
                &json!({"type":"array","prefixItems":[{"type":"string"}],"uniqueItems":true})
            ),
            json!({"type":"array","items":{"type":"string"}})
        );
    }
    #[test]
    fn enum_normalizes_and_required_matches() {
        assert_eq!(
            clean_parameters_schema(
                &json!({"properties":{"value":{"enum":[null," ","x"]},"unused":{"type":"number"}},"required":["value","missing"]})
            ),
            json!({"type":"object","properties":{"value":{"type":"string","enum":["x"]},"unused":{"type":"number"}},"required":["value"]})
        );
    }

    #[test]
    fn keyword_named_properties_survive_and_union_keywords_do_not_leak() {
        let schema = clean_parameters_schema(
            &json!({"type":"object","properties":{"properties":{"type":"object","properties":{"const":{"type":"string"}}},"title":{"type":"string"}},"required":["properties","title"]}),
        );
        assert_eq!(
            schema["properties"]["properties"]["properties"]["const"]["type"],
            "string"
        );
        assert!(schema["properties"]["title"].is_object());
        let union = clean_parameters_schema(
            &json!({"anyOf":[{"type":"object","title":"removed","properties":{"x":{"type":"string"}}},{"type":"null"}]}),
        );
        assert!(union.get("title").is_none());
        assert_eq!(union["properties"]["x"]["type"], "string");
    }
}
