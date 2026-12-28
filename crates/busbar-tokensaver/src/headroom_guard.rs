use serde_json::Value;
use std::collections::HashMap;

const PROTECTED: &[&str] = &["read", "grep", "edit", "write", "patch", "anchor"];
const KNOWN: &[&str] = &[
    "bash",
    "sh",
    "terminal",
    "shell",
    "exec",
    "cmd",
    "powershell",
    "command_runner",
    "run_terminal_cmd",
    "execute_command",
    "read_file",
    "write_file",
    "read",
    "f",
];

pub fn is_protected_tool_name(name: &str) -> bool {
    PROTECTED.contains(&name.trim().to_ascii_lowercase().as_str())
}

pub fn is_unknown_tool(name: &str) -> bool {
    let normalized = name.trim().to_ascii_lowercase();
    normalized.is_empty()
        || matches!(normalized.as_str(), "unknown" | "unknown_tool")
        || (!KNOWN.contains(&normalized.as_str()) && !is_protected_tool_name(&normalized))
}

pub fn unsafe_for_compression(request: &Value) -> bool {
    has_error_tool_result(request) || has_unsafe_tool_result(request)
}

pub fn has_error_tool_result(request: &Value) -> bool {
    let messages = request.get("messages").and_then(Value::as_array);
    if let Some(messages) = messages {
        for message in messages {
            let Some(message) = message.as_object() else {
                continue;
            };
            if is_error(message.get("is_error")) || is_error(message.get("status")) {
                let tool_message = string(message.get("role")) == "tool"
                    || blocks(message.get("content"))
                        .iter()
                        .any(|block| kind(block) == "tool_result");
                if tool_message {
                    return true;
                }
            }
            for block in blocks(message.get("content")) {
                if kind(block) == "tool_result"
                    && (is_error(block.get("is_error")) || is_error(block.get("status")))
                {
                    return true;
                }
            }
        }
    }
    items(request.get("input")).iter().any(|item| {
        kind(item) == "function_call_output"
            && (is_error(item.get("is_error")) || is_error(item.get("status")))
    })
}

pub fn has_unsafe_tool_result(request: &Value) -> bool {
    let names = tool_call_names(request);
    let unsafe_name = |name: &str| is_protected_tool_name(name) || is_unknown_tool(name);
    for message in items(request.get("messages")) {
        let Some(message) = message.as_object() else {
            continue;
        };
        if string(message.get("role")) == "tool" {
            let name = message
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    names
                        .get(&string(message.get("tool_call_id")))
                        .cloned()
                        .unwrap_or_default()
                });
            if unsafe_name(&name) {
                return true;
            }
        }
        for block in blocks(message.get("content")) {
            if kind(block) == "tool_result" {
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        names
                            .get(&string(block.get("tool_use_id")))
                            .cloned()
                            .unwrap_or_default()
                    });
                if unsafe_name(&name) {
                    return true;
                }
            }
        }
    }
    items(request.get("input")).iter().any(|item| {
        if kind(item) != "function_call_output" {
            return false;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                names
                    .get(&string(item.get("call_id")))
                    .cloned()
                    .unwrap_or_default()
            });
        unsafe_name(&name)
    })
}

fn tool_call_names(request: &Value) -> HashMap<String, String> {
    let mut names = HashMap::new();
    let mut record = |id: &str, name: &str| {
        if !id.is_empty() && !name.is_empty() {
            names.insert(id.to_owned(), name.to_owned());
        }
    };
    for message in items(request.get("messages")) {
        let Some(message) = message.as_object() else {
            continue;
        };
        for call in items(message.get("tool_calls")) {
            let id = string(call.get("id"));
            let function_name = call
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = if function_name.is_empty() {
                string(call.get("name"))
            } else {
                function_name.to_owned()
            };
            record(&id, &name);
        }
        if let Some(call) = message.get("function_call") {
            record(&string(call.get("id")), &string(call.get("name")));
        }
        for block in blocks(message.get("content")) {
            if kind(block) == "tool_use" {
                record(&string(block.get("id")), &string(block.get("name")));
            }
        }
    }
    for item in items(request.get("input")) {
        if kind(item) == "function_call" {
            let id = if string(item.get("call_id")).is_empty() {
                string(item.get("id"))
            } else {
                string(item.get("call_id"))
            };
            record(&id, &string(item.get("name")));
        }
    }
    names
}

fn items(value: Option<&Value>) -> &[Value] {
    value
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}
fn blocks(value: Option<&Value>) -> Vec<&Value> {
    match value {
        Some(Value::Array(values)) => values.iter().collect(),
        Some(Value::Object(_)) => vec![value.expect("checked value")],
        _ => Vec::new(),
    }
}
fn kind(value: &Value) -> &str {
    value.get("type").and_then(Value::as_str).unwrap_or("")
}
fn string(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_owned()
}
fn is_error(value: Option<&Value>) -> bool {
    value.is_some_and(|value| {
        value == &Value::Bool(true)
            || value
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("error"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn guard_fails_closed_for_errors_protected_unknown_and_dangling_tools() {
        for request in [
            json!({"messages":[{"role":"tool","name":"bash","is_error":true}]}),
            json!({"messages":[{"role":"tool","name":"Read","content":"x"}]}),
            json!({"messages":[{"role":"assistant","tool_calls":[{"id":"x","function":{"name":"some_mcp_tool"}}]},{"role":"tool","tool_call_id":"x"}]}),
            json!({"messages":[{"role":"tool","tool_call_id":"dangling"}]}),
        ] {
            assert!(unsafe_for_compression(&request));
        }
        let allowed = json!({"messages":[{"role":"assistant","tool_calls":[{"id":"x","function":{"name":"bash"}}]},{"role":"tool","tool_call_id":"x","content":"output"}]});
        assert!(!unsafe_for_compression(&allowed));
        assert!(has_error_tool_result(
            &json!({"input":[{"type":"function_call_output","status":"error"}]})
        ));
    }
}
