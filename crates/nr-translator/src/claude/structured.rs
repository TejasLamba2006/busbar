//! Carry OpenAI structured-output requirements into Claude Messages requests.

use serde_json::{Value, json};

pub const STRUCTURED_OUTPUT_TOOL: &str = "9router_structured_output";

/// Rewrites response_format into a forced schema tool or explicit system instruction.
pub fn carry_structured_output(body: &Value) -> Value {
    let mut result = body.clone();
    let Some(format) = result.get("response_format").cloned() else {
        return result;
    };
    let (kind, schema) = match format.as_str() {
        Some("json_object") => ("json_object", None),
        _ => (
            format
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            format.pointer("/json_schema/schema").cloned(),
        ),
    };
    if kind != "json_object" && kind != "json_schema" {
        result
            .as_object_mut()
            .map(|object| object.remove("response_format"));
        return result;
    }
    let tools = result.get("tools").and_then(Value::as_array);
    let reserved_name_used = tools.is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool.get("name").and_then(Value::as_str) == Some(STRUCTURED_OUTPUT_TOOL))
    });
    let thinking = result
        .pointer("/thinking/type")
        .and_then(Value::as_str)
        .is_some_and(|kind| matches!(kind, "enabled" | "adaptive"));
    if let Some(schema) = schema
        .as_ref()
        .filter(|_| tools.is_none_or(Vec::is_empty) && !reserved_name_used && !thinking)
    {
        let forced = json!({
            "name":STRUCTURED_OUTPUT_TOOL,
            "description":"Return the final answer as this JSON object.",
            "input_schema":schema
        });
        if let Some(tools) = result.get_mut("tools").and_then(Value::as_array_mut) {
            tools.push(forced);
        } else {
            result["tools"] = json!([forced]);
        }
        result["tool_choice"] = json!({"type":"tool","name":STRUCTURED_OUTPUT_TOOL});
    } else {
        let instruction = schema.map_or_else(
            || "Respond with a single valid JSON object. Output only the JSON, without prose or code fences.".to_owned(),
            |schema| format!("Respond with a single JSON value that matches this JSON schema. Output only the JSON, without prose or code fences.\n\n{schema}"),
        );
        append_system_text(&mut result, &instruction);
    }
    result
        .as_object_mut()
        .map(|object| object.remove("response_format"));
    result
}

fn append_system_text(body: &mut Value, text: &str) {
    match body.get_mut("system") {
        Some(Value::String(system)) => {
            system.push_str("\n\n");
            system.push_str(text);
        }
        Some(Value::Array(blocks)) => blocks.push(json!({"type":"text","text":text})),
        _ => body["system"] = json!(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_uses_forced_tool_unless_existing_tools_or_thinking_conflict() {
        let source = json!({"response_format":{"type":"json_schema","json_schema":{"schema":{"type":"object"}}}});
        let forced = carry_structured_output(&source);
        assert_eq!(forced["tools"][0]["name"], STRUCTURED_OUTPUT_TOOL);
        assert_eq!(forced["tool_choice"]["type"], "tool");
        assert!(forced.get("response_format").is_none());
        let with_thinking =
            json!({"response_format":"json_object","thinking":{"type":"enabled"},"system":"brief"});
        let fallback = carry_structured_output(&with_thinking);
        assert!(
            fallback["system"]
                .as_str()
                .is_some_and(|text| text.contains("single valid JSON object"))
        );
    }
}
