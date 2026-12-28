//! Responses function and freeform custom tool conversion.
use super::allowed_tools;
use serde_json::{Map, Value, json};

/// Convert declared and additional Responses tools to Chat function tools.
pub(super) fn convert_tools(
    object: &mut Map<String, Value>,
    additional: Vec<Value>,
    custom: &mut Vec<String>,
) -> busbar_core::Result<()> {
    let mut tools = object
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    tools.extend(additional);
    if tools.is_empty() {
        return Ok(());
    }
    let mut converted = Vec::new();
    for tool in tools {
        flatten(&tool, &mut converted, custom);
    }
    object.insert("tools".into(), Value::Array(converted));
    allowed_tools::relax_hosted_choice(object);
    Ok(())
}
fn flatten(tool: &Value, out: &mut Vec<Value>, custom: &mut Vec<String>) {
    if tool.get("type").and_then(Value::as_str) == Some("namespace") {
        for key in ["tools", "functions", "items"] {
            for child in tool
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                flatten(child, out, custom);
            }
        }
        return;
    }
    if tool.get("function").is_some() {
        out.push(tool.clone());
        return;
    }
    let raw = tool.get("name").and_then(Value::as_str).unwrap_or("");
    let name = raw.strip_prefix("functions.").unwrap_or(raw);
    if name.trim().is_empty() {
        return;
    }
    if tool.get("type").and_then(Value::as_str) == Some("custom") {
        if !custom.iter().any(|n| n == name) {
            custom.push(name.into());
        }
        let format = tool.get("format").unwrap_or(&Value::Null);
        let hint = [
            format.get("syntax").and_then(Value::as_str).unwrap_or(""),
            format
                .get("definition")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ]
        .into_iter()
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
        let description = [
            tool.get("description")
                .and_then(Value::as_str)
                .unwrap_or(""),
            &hint,
        ]
        .into_iter()
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        let mut function = json!({"name":name,"parameters":{"type":"object","properties":{"input":{"type":"string","description":"Raw freeform input for this custom tool"}},"required":["input"],"additionalProperties":false}});
        if !description.is_empty() {
            function["description"] = json!(description);
        }
        out.push(json!({"type":"function","function":function}));
        return;
    }
    let mut parameters = tool
        .get("parameters")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(|| Map::from_iter([("type".into(), json!("object"))]));
    if parameters.get("type").and_then(Value::as_str) == Some("object") {
        parameters.entry("properties").or_insert_with(|| json!({}));
    }
    let mut function = json!({"name":name,"parameters":Value::Object(parameters)});
    for key in ["description", "strict"] {
        if let Some(value) = tool.get(key) {
            function[key] = value.clone();
        }
    }
    out.push(json!({"type":"function","function":function}));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flattens_custom_namespace_and_normalizes_schema() {
        let mut body = json!({"tools":[{"type":"namespace","tools":[{"type":"function","name":"f","parameters":{"type":"object"}}]},{"type":"custom","name":"exec","format":{"syntax":"js"}}]});
        let mut custom = Vec::new();
        convert_tools(body.as_object_mut().unwrap(), vec![], &mut custom).unwrap();
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"],
            json!({})
        );
        assert_eq!(body["tools"][1]["function"]["description"], "js");
        assert_eq!(custom, ["exec"]);
    }
}
