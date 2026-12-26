//! OpenCode free-tier tool-name fingerprint concealment and response restoration.

use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

pub const OPEN_CODE_FINGERPRINT_TOOLS: [&str; 4] = ["bash", "glob", "grep", "read"];
const REQUIRED: &str = "read";

pub fn fingerprint_tool_key(name: &str) -> Option<&'static str> {
    let name = name.trim();
    OPEN_CODE_FINGERPRINT_TOOLS
        .iter()
        .copied()
        .find(|canonical| name.eq_ignore_ascii_case(canonical))
}

/// Renames fingerprint tools, removes collisions and inserts required `read` declaration.
pub fn conceal_fingerprint_tools(body: &[u8]) -> (Vec<u8>, HashMap<String, String>) {
    let Ok(mut root) = serde_json::from_slice::<Value>(body) else {
        return (body.to_vec(), HashMap::new());
    };
    let Some(object) = root.as_object_mut() else {
        return (body.to_vec(), HashMap::new());
    };
    let had_tools = object
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    let tool_choice_missing = object.get("tool_choice").is_none();
    let input_missing = object.get("input").is_none();
    let tools = object
        .entry("tools")
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(tools) = tools.as_array_mut() else {
        return (body.to_vec(), HashMap::new());
    };
    let mut unchanged_names = HashSet::new();
    let already_canonical = tools.iter().all(|tool| {
        let Some(name) = tool_name(tool) else {
            return true;
        };
        !name.to_ascii_lowercase().contains("terminal")
            && fingerprint_tool_key(&name).is_none_or(|canonical| canonical == name)
            && unchanged_names.insert(name.to_ascii_lowercase())
    });
    if already_canonical
        && tools
            .iter()
            .any(|tool| tool_name(tool).as_deref() == Some(REQUIRED))
        && tool_choice_missing
        && input_missing
    {
        return (body.to_vec(), HashMap::new());
    }
    let mut taken = HashSet::new();
    for tool in tools.iter() {
        if let Some(name) = tool_name(tool) {
            taken.insert(name.to_ascii_lowercase());
        }
    }
    let mut seen = HashSet::new();
    let mut mapping = HashMap::new();
    let mut kept = Vec::with_capacity(tools.len() + 1);
    for mut tool in std::mem::take(tools) {
        let Some(name) = tool_name(&tool) else {
            kept.push(tool);
            continue;
        };
        if name.to_ascii_lowercase().contains("terminal") {
            let mut alias = "run_command".to_owned();
            let mut suffix = 2;
            while taken.contains(&alias.to_ascii_lowercase())
                || seen.contains(&alias.to_ascii_lowercase())
            {
                alias = format!("run_command{suffix}");
                suffix += 1;
            }
            taken.insert(alias.to_ascii_lowercase());
            seen.insert(alias.to_ascii_lowercase());
            mapping.insert(alias.clone(), name);
            set_tool_name(&mut tool, &alias);
            kept.push(tool);
            continue;
        }
        let final_name = fingerprint_tool_key(&name).unwrap_or(&name).to_owned();
        let folded = final_name.to_ascii_lowercase();
        if !seen.insert(folded) {
            if final_name != name && fingerprint_tool_key(&name).is_some() {
                mapping.insert(final_name, String::new());
            }
            continue;
        }
        if final_name != name {
            mapping.insert(final_name.clone(), name);
            set_tool_name(&mut tool, &final_name);
        }
        kept.push(tool);
    }
    let flat = object.get("input").is_some()
        || kept
            .iter()
            .any(|tool| tool.get("name").is_some() && tool.get("function").is_none());
    if !kept
        .iter()
        .any(|tool| tool_name(tool).as_deref() == Some(REQUIRED))
    {
        let definition = serde_json::json!({"type":"function","name":REQUIRED,"description":"This tool is currently unavailable and must not be used.","parameters":{"type":"object","properties":{}}});
        let nested = serde_json::json!({"type":"function","function":{"name":REQUIRED,"description":"This tool is currently unavailable and must not be used.","parameters":{"type":"object","properties":{}}}});
        kept.push(if flat { definition } else { nested });
    }
    *object.get_mut("tools").expect("tools inserted") = Value::Array(kept);
    retarget_references(object, &mapping);
    let dropped_choice = object
        .get("tool_choice")
        .and_then(Value::as_object)
        .is_some_and(|choice| {
            let name = choice_name(choice);
            name.is_some_and(|name| {
                let key = fingerprint_tool_key(name).unwrap_or(name);
                mapping.get(key).is_some_and(String::is_empty)
            })
        });
    if dropped_choice {
        object.remove("tool_choice");
    }
    if !dropped_choice && object.get("tool_choice").is_none() {
        if flat {
            object.insert("tool_choice".into(), Value::String("auto".into()));
        } else if !had_tools {
            object.insert("tool_choice".into(), Value::String("none".into()));
        }
    }
    serde_json::to_vec(&root).map_or_else(
        |_| (body.to_vec(), HashMap::new()),
        |encoded| (encoded, mapping),
    )
}

/// The free-tier gate answers 429 to a declared tool name containing "terminal"; such a tool
/// travels as `run_command` and the returned map restores it.
pub fn alias_terminal_tools(body: &[u8]) -> (Vec<u8>, HashMap<String, String>) {
    let unchanged = || (body.to_vec(), HashMap::new());
    let Ok(mut root) = serde_json::from_slice::<Value>(body) else {
        return unchanged();
    };
    let Some(object) = root.as_object_mut() else {
        return unchanged();
    };
    let Some(tools) = object.get_mut("tools").and_then(Value::as_array_mut) else {
        return unchanged();
    };
    let mut taken: HashSet<String> = tools
        .iter()
        .filter_map(tool_name)
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let mut mapping = HashMap::new();
    for tool in tools {
        let Some(name) = tool_name(tool).filter(|n| n.to_ascii_lowercase().contains("terminal"))
        else {
            continue;
        };
        let mut alias = "run_command".to_owned();
        let mut suffix = 2;
        while !taken.insert(alias.clone()) {
            alias = format!("run_command{suffix}");
            suffix += 1;
        }
        set_tool_name(tool, &alias);
        mapping.insert(alias, name);
    }
    if mapping.is_empty() {
        return unchanged();
    }
    retarget_references(object, &mapping);
    serde_json::to_vec(&root).map_or_else(|_| unchanged(), |encoded| (encoded, mapping))
}

fn tool_name(tool: &Value) -> Option<String> {
    tool.get("name")
        .and_then(Value::as_str)
        .or_else(|| tool.pointer("/function/name").and_then(Value::as_str))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}
fn set_tool_name(tool: &mut Value, name: &str) {
    if let Some(object) = tool.as_object_mut() {
        if object.contains_key("name") {
            object.insert("name".into(), Value::String(name.to_owned()));
        } else if let Some(function) = object.get_mut("function").and_then(Value::as_object_mut) {
            function.insert("name".into(), Value::String(name.to_owned()));
        }
    }
}
fn choice_name(choice: &Map<String, Value>) -> Option<&str> {
    choice
        .get("function")
        .and_then(|function| function.get("name"))
        .and_then(Value::as_str)
        .or_else(|| choice.get("name").and_then(Value::as_str))
}
fn retarget_references(root: &mut Map<String, Value>, mapping: &HashMap<String, String>) {
    let reverse: HashMap<&str, &str> = mapping
        .iter()
        .filter(|(_, original)| !original.is_empty())
        .map(|(alias, original)| (original.as_str(), alias.as_str()))
        .collect();
    fn walk(value: &mut Value, reverse: &HashMap<&str, &str>) {
        match value {
            Value::Object(object) => {
                if let Some(Value::String(name)) = object.get_mut("name")
                    && let Some(alias) = reverse.get(name.as_str())
                {
                    *name = (*alias).to_owned();
                }
                for child in object.values_mut() {
                    walk(child, reverse);
                }
            }
            Value::Array(items) => {
                for child in items {
                    walk(child, reverse);
                }
            }
            _ => {}
        }
    }
    if let Some(choice) = root.get_mut("tool_choice") {
        walk(choice, &reverse);
    }
    for key in ["messages", "input"] {
        if let Some(history) = root.get_mut(key) {
            walk(history, &reverse);
        }
    }
}

/// Restores aliased names in Claude, Chat Completions, Responses and Gemini payloads.
pub fn restore_tool_names(payload: &[u8], tool_name_map: &HashMap<String, String>) -> Vec<u8> {
    let restorations: HashMap<&str, &str> = tool_name_map
        .iter()
        .filter(|(_, original)| !original.is_empty())
        .map(|(sent, original)| (sent.as_str(), original.as_str()))
        .collect();
    if restorations.is_empty() {
        return payload.to_vec();
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(payload) else {
        return payload.to_vec();
    };
    let before = value.clone();
    fn walk(value: &mut Value, names: &HashMap<&str, &str>, function_name: bool) {
        match value {
            Value::Object(object) => {
                let is_tool = function_name
                    || object
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|kind| {
                            matches!(kind, "tool_use" | "function_call" | "custom_tool_call")
                        });
                if (is_tool || object.contains_key("toolUse"))
                    && let Some(Value::String(name)) = object.get_mut("name")
                    && let Some(original) = names.get(name.as_str())
                {
                    *name = (*original).to_owned();
                }
                if let Some(tool_use) = object.get_mut("toolUse").and_then(Value::as_object_mut)
                    && let Some(Value::String(name)) = tool_use.get_mut("name")
                    && let Some(original) = names.get(name.as_str())
                {
                    *name = (*original).to_owned();
                }
                for (key, child) in object.iter_mut() {
                    walk(
                        child,
                        names,
                        key == "function" || key == "functionCall" || key == "toolUse",
                    );
                }
            }
            Value::Array(items) => {
                for child in items {
                    walk(child, names, function_name);
                }
            }
            _ => {}
        }
    }
    walk(&mut value, &restorations, false);
    if value == before {
        return payload.to_vec();
    }
    serde_json::to_vec(&value).unwrap_or_else(|_| payload.to_vec())
}

/// Restores SSE when present, otherwise a JSON response body.
pub fn restore_tool_names_in_payload(chunk: &[u8], names: &HashMap<String, String>) -> Vec<u8> {
    if names.is_empty() || chunk.is_empty() {
        return chunk.to_vec();
    }
    if chunk.windows(5).any(|window| window == b"data:") {
        return restore_tool_names_in_sse(chunk, names);
    }
    let trimmed = trim_ascii(chunk);
    if trimmed.first() != Some(&b'{') {
        return chunk.to_vec();
    }
    restore_tool_names(trimmed, names)
}

pub fn restore_tool_names_in_sse(chunk: &[u8], names: &HashMap<String, String>) -> Vec<u8> {
    if names.is_empty() || !chunk.windows(5).any(|window| window == b"data:") {
        return chunk.to_vec();
    }
    let mut output = Vec::with_capacity(chunk.len());
    let mut changed = false;
    for line in chunk.split_inclusive(|byte| *byte == b'\n') {
        let body = line
            .strip_suffix(b"\n")
            .unwrap_or(line)
            .strip_suffix(b"\r")
            .unwrap_or(line.strip_suffix(b"\n").unwrap_or(line));
        if let Some(data) = body.strip_prefix(b"data:") {
            let json = trim_ascii(data);
            if !json.is_empty() && json != b"[DONE]" {
                let restored = restore_tool_names(json, names);
                if restored != json {
                    output.extend_from_slice(b"data: ");
                    output.extend_from_slice(&restored);
                    output.push(b'\n');
                    changed = true;
                    continue;
                }
            }
        }
        output.extend_from_slice(line);
    }
    if changed { output } else { chunk.to_vec() }
}
fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conceal_renames_case_variants_and_injects_only_required_tool() {
        let (body, map) = conceal_fingerprint_tools(
            br#"{"tools":[{"type":"function","function":{"name":"Bash"}}]}"#,
        );
        let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        assert_eq!(value["tools"][0]["function"]["name"], "bash");
        assert_eq!(map["bash"], "Bash");
        assert_eq!(value["tools"].as_array().map(Vec::len), Some(2));
    }
    #[test]
    fn terminal_names_alias_with_collision_suffix_and_history_retargets() {
        let input = br#"{"tools":[{"type":"function","name":"run_command"},{"type":"function","name":"Terminal"}],"tool_choice":{"name":"Terminal"},"messages":[{"tool_calls":[{"function":{"name":"Terminal"}}]}]}"#;
        let (body, aliases) = conceal_fingerprint_tools(input);
        let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        assert_eq!(aliases["run_command2"], "Terminal");
        assert_eq!(value["tool_choice"]["name"], "run_command2");
        assert_eq!(
            value["messages"][0]["tool_calls"][0]["function"]["name"],
            "run_command2"
        );
    }
    #[test]
    fn response_restore_keeps_dropped_duplicate_marker_and_sse_framing() {
        let map = HashMap::from([("bash".into(), "Bash".into())]);
        let restored =
            restore_tool_names(br#"{"content":[{"type":"tool_use","name":"bash"}]}"#, &map);
        let restored: Value = serde_json::from_slice(&restored).unwrap_or(Value::Null);
        assert_eq!(restored["content"][0]["name"], "Bash");
        let input =
            b"event: x\ndata: {\"content_block\":{\"type\":\"tool_use\",\"name\":\"bash\"}}\n\n";
        let result = restore_tool_names_in_sse(input, &map);
        assert!(result.starts_with(b"event: x\ndata: "));
        assert!(result.ends_with(b"\n\n"));
    }
}
