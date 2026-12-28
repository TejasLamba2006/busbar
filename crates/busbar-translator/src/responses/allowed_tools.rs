//! Fail-closed filtering for Responses `allowed_tools` choices.
use busbar_core::{Error, Result};
use serde_json::{Map, Value, json};

/// Filter declarations according to the Responses allowed-tools selector.
pub(super) fn filter(object: &mut Map<String, Value>) -> Result<()> {
    let Some(choice) = object.get("tool_choice").and_then(Value::as_object) else {
        return Ok(());
    };
    if choice.get("type").and_then(Value::as_str) != Some("allowed_tools") {
        return Ok(());
    }
    let nested = choice.get("allowed_tools").and_then(Value::as_object);
    let mode = choice
        .get("mode")
        .and_then(Value::as_str)
        .or_else(|| nested.and_then(|v| v.get("mode")).and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !["", "auto", "required", "any", "none"].contains(&mode.as_str()) {
        return Err(Error::bad_request("invalid tool choice"));
    }
    let entries = choice
        .get("tools")
        .and_then(Value::as_array)
        .or_else(|| {
            nested
                .and_then(|v| v.get("tools"))
                .and_then(Value::as_array)
        })
        .cloned()
        .unwrap_or_default();
    let declared = object
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let filtered: Vec<Value> = declared
        .into_iter()
        .filter(|tool| {
            let name = tool
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            !name.is_empty() && entries.iter().any(|entry| matches_entry(name, entry))
        })
        .collect();
    if filtered.is_empty() {
        return Err(Error::bad_request("invalid tool choice"));
    }
    object.insert("tools".into(), Value::Array(filtered));
    object.insert(
        "tool_choice".into(),
        json!(match mode.as_str() {
            "none" => "none",
            "any" | "required" => "required",
            _ => "auto",
        }),
    );
    Ok(())
}

/// Relax hosted-tool pins which Chat Completions cannot express.
pub(super) fn relax_hosted_choice(object: &mut Map<String, Value>) {
    let hosted = object
        .get("tool_choice")
        .and_then(Value::as_object)
        .and_then(|choice| choice.get("type"))
        .and_then(Value::as_str)
        .is_some_and(is_hosted);
    if hosted {
        object.insert("tool_choice".into(), json!("auto"));
    }
}
fn matches_entry(name: &str, entry: &Value) -> bool {
    let Some(m) = entry.as_object() else {
        return false;
    };
    let kind = m
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if kind == "namespace"
        || is_hosted(&kind)
        || ["namespace", "namespace_name", "namespaceName"]
            .iter()
            .any(|key| m.contains_key(*key))
    {
        return false;
    }
    for container in [
        Some(m),
        m.get("function").and_then(Value::as_object),
        m.get("custom").and_then(Value::as_object),
    ]
    .into_iter()
    .flatten()
    {
        if ["namespace", "namespace_name", "namespaceName"]
            .iter()
            .any(|key| container.contains_key(*key))
        {
            return false;
        }
    }
    m.get("name")
        .and_then(Value::as_str)
        .or_else(|| {
            m.get("function")
                .and_then(|v| v.get("name"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            m.get("custom")
                .and_then(|v| v.get("name"))
                .and_then(Value::as_str)
        })
        == Some(name)
}
pub(crate) fn is_hosted(name: &str) -> bool {
    [
        "web_search",
        "web_search_preview",
        "web_search_2025_08_26",
        "web_search_preview_2025_03_11",
        "file_search",
        "code_interpreter",
        "image_generation",
        "computer_use_preview",
        "mcp",
    ]
    .contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters_by_exact_function_and_fails_closed() {
        let mut body=serde_json::from_value::<Value>(json!({"tools":[{"function":{"name":"a"}},{"function":{"name":"b"}}],"tool_choice":{"type":"allowed_tools","mode":"required","tools":[{"type":"function","name":"b"}]}})).unwrap();
        filter(body.as_object_mut().unwrap()).unwrap();
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        assert_eq!(body["tool_choice"], "required");
        let mut bad = json!({"tools":[{"function":{"name":"a"}}],"tool_choice":{"type":"allowed_tools","tools":[]}});
        assert!(filter(bad.as_object_mut().unwrap()).is_err());
    }
}
