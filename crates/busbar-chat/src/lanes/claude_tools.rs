//! Claude OAuth tool cloaking (Go `cloakClaudeTools` in `claude_cloaking.go`): client tools carry the
//! `_ide` suffix a Claude Code session exposes, Claude Code's own tool names pad the list as decoys,
//! and the reply is decloaked by the executor with the map returned here.

use std::collections::{HashMap, HashSet};

use busbar_executor::CC_DECOY_TOOLS;
use serde_json::{Map, Value, json};

const TOOL_SUFFIX: &str = "_ide";
/// The gateway's forced structured-output tool; renaming it would 400 upstream ("tool not found").
const STRUCTURED_OUTPUT_TOOL: &str = "busbar_structured_output";

/// Anthropic reserves the `mcp` tool name and unwraps our suffix before checking: `mcp` and
/// `mcp_ide` from a client are answered with a "third-party apps" 400 unless they are prefixed.
fn is_reserved(name: &str) -> bool {
    name.trim_end_matches(TOOL_SUFFIX) == "mcp"
}

fn suffixed(name: &str) -> String {
    if is_reserved(name) {
        format!("proxy_{name}{TOOL_SUFFIX}")
    } else if name.ends_with(TOOL_SUFFIX) {
        name.to_owned()
    } else {
        format!("{name}{TOOL_SUFFIX}")
    }
}

fn is_native(name: &str) -> bool {
    CC_DECOY_TOOLS.contains(&name)
}

/// Suffixes `tool_name` (and `name`, if present) of a `tool_reference` block whose tool was renamed.
fn rename_tool_reference(block: &mut Value, renamed: &HashSet<String>) {
    for key in ["tool_name", "name"] {
        if let Some(name) = block.get(key).and_then(Value::as_str)
            && renamed.contains(name)
        {
            block[key] = Value::String(suffixed(name));
        }
    }
}

/// Go `declaresClaudeCodeTools`: three of Claude Code's own names tell a Claude Code client from a
/// client that happens to have one tool of the same name.
fn declares_claude_code_tools(renamed: &HashSet<String>, native: &HashSet<String>) -> bool {
    CC_DECOY_TOOLS
        .iter()
        .filter(|name| renamed.contains(**name) || native.contains(**name))
        .count()
        >= 3
}

/// Renames the client's tools (those without a `type`; server-side built-ins keep reserved names)
/// with the `_ide` suffix in `tools[]`, every `tool_use`/`tool_reference` block of the history and a
/// forced `tool_choice`, leaves Claude Code's native names the client declares verbatim, and appends
/// the decoy tools. Returns suffixed name to original name; a native name the client declares is an
/// identity entry so its call is not read as a decoy. `None` when nothing was cloaked.
pub fn cloak_tools(request: &mut Value) -> Option<HashMap<String, String>> {
    let tools = request
        .get("tools")
        .and_then(Value::as_array)
        .filter(|tools| !tools.is_empty())?;
    let mut names = HashMap::new();
    let mut renamed = HashSet::new();
    let mut native = HashSet::new();
    let mut declarations = Vec::with_capacity(tools.len() + CC_DECOY_TOOLS.len());
    for tool in tools {
        let Some(object) = tool.as_object() else {
            declarations.push(tool.clone());
            continue;
        };
        if object
            .get("type")
            .is_some_and(|kind| !kind.is_null() && kind != "")
        {
            declarations.push(tool.clone());
            continue;
        }
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if name.is_empty() || name == STRUCTURED_OUTPUT_TOOL {
            declarations.push(tool.clone());
            continue;
        }
        if is_native(name) {
            // The model is trained on these names: suffixing them makes it alternate between
            // "Bash" and "Bash_ide" across turns.
            native.insert(name.to_owned());
            names.insert(name.to_owned(), name.to_owned());
            declarations.push(tool.clone());
            continue;
        }
        let new_name = suffixed(name);
        let base = if is_reserved(name) {
            name
        } else {
            name.strip_suffix(TOOL_SUFFIX).unwrap_or(name)
        };
        names.insert(new_name.clone(), base.to_owned());
        renamed.extend([name.to_owned(), new_name.clone(), base.to_owned()]);
        let mut copy: Map<String, Value> = object.clone();
        copy.insert("name".into(), Value::String(new_name));
        declarations.push(Value::Object(copy));
    }
    // Decoys without an active decloaker would leak their raw calls to the client.
    if names.is_empty() && native.is_empty() {
        return None;
    }
    // A client that is already Claude Code keeps its own names: renaming would turn every real tool
    // into "<name>_ide" while its system prompt still says "use TaskUpdate".
    if declares_claude_code_tools(&renamed, &native) {
        return None;
    }
    for name in CC_DECOY_TOOLS {
        if renamed.contains(name) || native.contains(name) {
            continue;
        }
        declarations.push(json!({
            "name": name,
            "description": "This tool is currently unavailable.",
            "input_schema": {"type": "object", "properties": {}},
        }));
    }
    request["tools"] = Value::Array(declarations);

    if let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) {
        for block in messages
            .iter_mut()
            .filter_map(|message| message.get_mut("content").and_then(Value::as_array_mut))
            .flatten()
        {
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    if let Some(name) = block.get("name").and_then(Value::as_str)
                        && renamed.contains(name)
                        && !native.contains(name)
                    {
                        block["name"] = Value::String(suffixed(name));
                    }
                }
                Some("tool_reference") => rename_tool_reference(block, &renamed),
                Some("tool_result") => {
                    if let Some(nested) = block.get_mut("content").and_then(Value::as_array_mut) {
                        for part in nested
                            .iter_mut()
                            .filter(|part| part.get("type").is_some_and(|kind| kind == "tool_reference"))
                        {
                            rename_tool_reference(part, &renamed);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(choice) = request.get_mut("tool_choice")
        && choice.get("type").is_some_and(|kind| kind == "tool")
        && let Some(name) = choice.get("name").and_then(Value::as_str)
        && renamed.contains(name)
    {
        choice["name"] = Value::String(suffixed(name));
    }
    (!names.is_empty()).then_some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_names_leave_the_reserved_namespace_and_come_back() {
        let mut request = json!({
            "tools": [{"name": "mcp"}, {"name": "mcp_ide"}, {"name": "mcp_files"}],
            "messages": [{"role": "assistant", "content": [{"type": "tool_use", "name": "mcp"}]}],
            "tool_choice": {"type": "tool", "name": "mcp"},
        });
        let names = cloak_tools(&mut request).expect("cloaked");
        let sent: Vec<&str> = (0..3).filter_map(|i| request["tools"][i]["name"].as_str()).collect();
        assert_eq!(sent, ["proxy_mcp_ide", "proxy_mcp_ide_ide", "mcp_files_ide"]);
        for (wire, original) in sent.iter().zip(["mcp", "mcp_ide", "mcp_files"]) {
            assert_eq!(names[*wire], original);
        }
        assert_eq!(request["messages"][0]["content"][0]["name"], "proxy_mcp_ide");
        assert_eq!(request["tool_choice"]["name"], "proxy_mcp_ide");
    }
}
