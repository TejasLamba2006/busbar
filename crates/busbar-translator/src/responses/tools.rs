//! Responses function and freeform custom tool conversion.
use super::{allowed_tools, namespaces::{self, Namespaces}};
use serde_json::{Map, Value, json};

/// Convert declared and additional Responses tools to Chat function tools.
pub(super) fn convert_tools(
    object: &mut Map<String, Value>,
    tools: Vec<Value>,
    namespaces: &Namespaces,
    custom: &mut Vec<String>,
) -> busbar_core::Result<()> {
    if tools.is_empty() {
        return Ok(());
    }
    let mut converted = Vec::new();
    for tool in tools {
        flatten(&tool, None, namespaces, &mut converted, custom);
    }
    object.insert("tools".into(), Value::Array(converted));
    allowed_tools::relax_hosted_choice(object);
    Ok(())
}
fn flatten(
    tool: &Value,
    namespace: Option<&str>,
    namespaces: &Namespaces,
    out: &mut Vec<Value>,
    custom: &mut Vec<String>,
) {
    if tool.get("type").and_then(Value::as_str) == Some("namespace") {
        let own = namespaces::namespace_of(tool, "name");
        for child in namespaces::children(tool) {
            flatten(child, own.as_deref().or(namespace), namespaces, out, custom);
        }
        return;
    }
    let bare = namespaces::bare_name(tool);
    let wire = namespace.and_then(|own| namespaces.wire(own, bare));
    if wire.is_some_and(|wire| out.iter().any(|sent| sent["function"]["name"] == wire)) {
        return;
    }
    let name = wire.unwrap_or(bare);
    let renamed = namespace.filter(|_| name != bare).map(|own| format!("Namespace: {own}."));
    if tool.get("function").is_some() {
        let mut tool = tool.clone();
        if renamed.is_some() {
            tool["function"]["name"] = json!(name);
        }
        out.push(tool);
        return;
    }
    if name.trim().is_empty() {
        return;
    }
    let description = tool.get("description").and_then(Value::as_str).unwrap_or("");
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
        let description = [renamed.as_deref().unwrap_or(""), description, &hint]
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
    if let Some(renamed) = renamed {
        function["description"] = json!(format!("{renamed}\n\n{description}").trim_end());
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
        let tools = body["tools"].as_array().unwrap().clone();
        convert_tools(body.as_object_mut().unwrap(), tools, &Namespaces::default(), &mut custom).unwrap();
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"],
            json!({})
        );
        assert_eq!(body["tools"][1]["function"]["description"], "js");
        assert_eq!(custom, ["exec"]);
    }
}
