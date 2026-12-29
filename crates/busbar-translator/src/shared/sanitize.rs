//! Sanitization for arguments sent through Claude tool calls.

use serde_json::{Map, Value};
use std::collections::HashSet;

/// Tools the client declared with a schema of its own, by [`tool_key`]; their arguments stay as sent.
pub type OwnSchemaTools = HashSet<String>;

/// The name a tool is looked up by: lowercase, without the `proxy_` prefix or `_ide` suffix.
fn tool_key(name: &str) -> String {
    let name = name.strip_prefix("proxy_").unwrap_or(name);
    name.strip_suffix("_ide").unwrap_or(name).to_ascii_lowercase()
}

/// The argument [`sanitize_tool_args`] rewrites a tool's aliases to; its families must match the ones there.
fn canonical_key(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "read" | "read_file" | "view_file" | "write" | "write_file" | "write_to_file" | "edit"
        | "edit_file" | "replace_file_content" => "file_path",
        "glob" | "grep" => "pattern",
        "bash" | "run_command" | "terminal" => "command",
        "skill" => "skill",
        "agent" | "subagent" | "task" => "prompt",
        _ if tool.contains("search") => "query",
        _ if tool.contains("fetch") || tool == "read_url" => "url",
        _ => return None,
    })
}

/// Reads the declared tools of a Claude, Chat or Responses request and returns those whose schema
/// has properties but not the canonical key. Empty for Claude Code's own tools.
pub fn own_schema_tools(request: &Value) -> OwnSchemaTools {
    request
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            let declared = tool.get("function").unwrap_or(tool);
            let name = tool_key(declared.get("name")?.as_str()?);
            let key = canonical_key(&name)?;
            let schema = declared.get("input_schema").or_else(|| declared.get("parameters"))?;
            let properties = schema.get("properties")?.as_object()?;
            (!properties.is_empty() && !properties.contains_key(key)).then_some(name)
        })
        .collect()
}

/// [`sanitize_tool_args`] for every tool but those in `own_tools`.
pub fn sanitize_declared_tool_args(tool: &str, raw: &str, own_tools: &OwnSchemaTools) -> String {
    if !own_tools.is_empty() && own_tools.contains(&tool_key(tool)) {
        return raw.to_owned();
    }
    sanitize_tool_args(tool, raw)
}

/// Sanitizes JSON arguments for common Claude Code tools; preserves unknown tools byte-for-byte where possible.
pub fn sanitize_tool_args(tool: &str, raw: &str) -> String {
    let input = if raw.trim().is_empty() || raw.trim() == "null" {
        "{}"
    } else {
        raw
    };
    let Ok(mut value) = serde_json::from_str::<Value>(input) else {
        return raw.to_owned();
    };
    if let Some(text) = value.as_str() {
        let name = tool
            .strip_prefix("proxy_")
            .unwrap_or(tool)
            .to_ascii_lowercase();
        if name.contains("search") || name == "websearch" {
            return serde_json::json!({"query":text}).to_string();
        }
        return raw.to_owned();
    }
    let Some(args) = value.as_object_mut() else {
        return raw.to_owned();
    };
    let name = tool.strip_prefix("proxy_").unwrap_or(tool);
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "read" | "read_file" | "view_file" => sanitize_read(args),
        "write" | "write_file" | "write_to_file" => sanitize_write(args),
        "edit" | "edit_file" | "replace_file_content" => sanitize_edit(args),
        "glob" | "grep" => sanitize_pattern(args),
        "bash" | "run_command" | "terminal" => sanitize_bash(args),
        "monitor" => sanitize_monitor(args),
        "skill" => sanitize_skill(args),
        "agent" | "agent_ide" | "subagent" | "task" => sanitize_agent(args),
        _ if lower.contains("search") || lower == "websearch" => sanitize_search(args),
        _ if lower.contains("fetch") || lower == "read_url" => sanitize_fetch(args, raw),
        _ => return raw.to_owned(),
    }
    serde_json::to_string(&value).unwrap_or_else(|_| raw.to_owned())
}

fn set_alias(args: &mut Map<String, Value>, destination: &str, aliases: &[&str]) {
    if args.contains_key(destination) {
        return;
    }
    for alias in aliases {
        if let Some(value) = args
            .get(*alias)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
        {
            args.insert(
                destination.to_owned(),
                Value::String(value.trim().to_owned()),
            );
            args.remove(*alias);
            return;
        }
    }
}

fn remove_keys(args: &mut Map<String, Value>, keys: &[&str]) {
    for key in keys {
        args.remove(*key);
    }
}

fn is_valid_pdf_pages_arg(pages: &str) -> bool {
    let Some((first, last)) = pages.split_once('-') else {
        return !pages.is_empty() && pages.bytes().all(|byte| byte.is_ascii_digit());
    };
    !first.is_empty()
        && !last.is_empty()
        && first.bytes().all(|byte| byte.is_ascii_digit())
        && last.bytes().all(|byte| byte.is_ascii_digit())
        && !last.contains('-')
}

fn sanitize_read(args: &mut Map<String, Value>) {
    set_alias(args, "file_path", &["path", "filePath", "filename", "file"]);
    remove_keys(args, &["thought", "explanation", "comment"]);
    for key in ["limit", "offset"] {
        if let Some(value) = args.get(key).cloned() {
            let parsed = value.as_i64().or_else(|| {
                value
                    .as_str()
                    .and_then(|text| text.split_whitespace().next()?.parse::<i64>().ok())
            });
            match (key, parsed) {
                ("limit", Some(n)) if n > 0 => {
                    args.insert(key.into(), Value::from(n.min(2000)));
                }
                ("offset", Some(n)) => {
                    args.insert(key.into(), Value::from(n.max(0)));
                }
                ("limit", _) => {
                    args.remove(key);
                }
                _ => {}
            }
        }
    }
    let valid_pages = args
        .get("file_path")
        .and_then(Value::as_str)
        .is_some_and(|path| path.to_ascii_lowercase().ends_with(".pdf"))
        && args
            .get("pages")
            .and_then(Value::as_str)
            .is_some_and(is_valid_pdf_pages_arg);
    if !valid_pages {
        args.remove("pages");
    }
}

fn sanitize_write(args: &mut Map<String, Value>) {
    set_alias(args, "file_path", &["path", "filePath", "filename", "file"]);
    set_alias(
        args,
        "content",
        &["contents", "text", "body", "data", "code"],
    );
    remove_keys(
        args,
        &["description", "title", "comment", "explanation", "thought"],
    );
}

fn sanitize_edit(args: &mut Map<String, Value>) {
    set_alias(args, "file_path", &["path", "filePath", "filename", "file"]);
    set_alias(
        args,
        "old_string",
        &[
            "old_str",
            "oldStr",
            "old_text",
            "oldText",
            "old",
            "old_content",
            "oldString",
        ],
    );
    set_alias(
        args,
        "new_string",
        &[
            "new_str",
            "newStr",
            "new_text",
            "newText",
            "new",
            "new_content",
            "newString",
        ],
    );
    if !args.contains_key("replace_all")
        && let Some(value) = args.get("replaceAll").and_then(Value::as_bool)
    {
        args.insert("replace_all".into(), Value::Bool(value));
        args.remove("replaceAll");
    }
    remove_keys(
        args,
        &["description", "title", "comment", "explanation", "thought"],
    );
}

fn sanitize_pattern(args: &mut Map<String, Value>) {
    set_alias(
        args,
        "pattern",
        &["query", "regex", "search", "search_pattern"],
    );
    set_alias(args, "path", &["dir", "directory", "folder"]);
    remove_keys(args, &["thought", "explanation", "n"]);
}

fn unwrap_maps(args: &mut Map<String, Value>) {
    for wrapper in ["input", "params", "arguments", "parameters"] {
        if let Some(values) = args.get(wrapper).and_then(Value::as_object).cloned() {
            for (key, value) in values {
                args.entry(key).or_insert(value);
            }
        }
    }
}

fn sanitize_search(args: &mut Map<String, Value>) {
    unwrap_maps(args);
    if let Some(Value::Array(query)) = args.get("query")
        && let Some(value) = query.first().and_then(Value::as_str)
    {
        args.insert("query".into(), Value::String(value.trim().to_owned()));
    }
    if !args.contains_key("query") {
        set_alias(
            args,
            "query",
            &[
                "q",
                "search_query",
                "search_terms",
                "keyword",
                "prompt",
                "text",
            ],
        );
        if !args.contains_key("query") {
            for key in ["queries", "search_queries"] {
                let first = args
                    .get(key)
                    .and_then(Value::as_array)
                    .and_then(|values| values.first());
                if let Some(text) = first
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    args.insert("query".into(), Value::String(text.to_owned()));
                    break;
                }
                if let Some(text) = first
                    .and_then(|value| value.get("query").or_else(|| value.get("q")))
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    args.insert("query".into(), Value::String(text.to_owned()));
                    break;
                }
            }
        }
    }
    if let Some(text) = args.get("query").and_then(Value::as_str) {
        args.insert("query".into(), Value::String(text.trim().to_owned()));
    }
    if args
        .get("query")
        .and_then(Value::as_str)
        .is_none_or(|query| query.trim().is_empty())
    {
        let fallback = args
            .values()
            .find_map(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::trim)
            .unwrap_or("search")
            .to_owned();
        args.insert("query".into(), Value::String(fallback));
    }
}

fn sanitize_fetch(args: &mut Map<String, Value>, raw: &str) {
    unwrap_maps(args);
    set_alias(
        args,
        "url",
        &["uri", "link", "href", "website", "target_url"],
    );
    if !args.get("url").is_some_and(Value::is_string) {
        if args.get("url").is_some_and(Value::is_null) {
            args.remove("url");
        }
        let fallback = args
            .values()
            .find_map(Value::as_str)
            .filter(|value| value.starts_with("http://") || value.starts_with("https://"))
            .map(str::to_owned)
            .or_else(|| {
                let value = raw.trim().trim_matches('"');
                (value.starts_with("http://") || value.starts_with("https://"))
                    .then(|| value.to_owned())
            });
        if let Some(url) = fallback {
            args.insert("url".into(), Value::String(url));
        }
    }
}

fn sanitize_bash(args: &mut Map<String, Value>) {
    set_alias(args, "command", &["cmd", "CommandLine", "script"]);
    remove_keys(
        args,
        &["cmd", "CommandLine", "script", "thought", "explanation"],
    );
}

fn sanitize_monitor(args: &mut Map<String, Value>) {
    if args
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| !command.trim().is_empty())
    {
        args.remove("ws");
    } else if args.get("ws").is_some_and(|value| !value.is_null()) {
        args.remove("command");
    }
    remove_keys(args, &["thought", "explanation"]);
}

fn sanitize_skill(args: &mut Map<String, Value>) {
    set_alias(args, "skill", &["name", "skill_name", "skillName"]);
    remove_keys(args, &["thought", "explanation"]);
}

fn sanitize_agent(args: &mut Map<String, Value>) {
    set_alias(
        args,
        "prompt",
        &["task", "instruction", "content", "message"],
    );
    if args
        .get("description")
        .and_then(Value::as_str)
        .is_none_or(|text| text.trim().is_empty())
    {
        let description = ["title", "summary", "task_description", "name", "desc"]
            .iter()
            .find_map(|key| {
                args.get(*key)
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                    .map(str::trim)
                    .map(str::to_owned)
            })
            .or_else(|| {
                args.get("prompt")
                    .and_then(Value::as_str)
                    .map(|text| {
                        text.split_whitespace()
                            .take(5)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .filter(|text| !text.is_empty())
            })
            .unwrap_or_else(|| "Run subagent task".to_owned());
        args.insert("description".into(), Value::String(description));
    }
    remove_keys(args, &["thought", "explanation"]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn normalizes_read_limits_paths_and_pdf_pages() {
        let result: Value = serde_json::from_str(&sanitize_tool_args(
            "Read",
            r#"{"path":" /tmp/a.pdf ","limit":"9000","offset":"-2","pages":"1-2","thought":"x"}"#,
        ))
        .unwrap_or(Value::Null);
        assert_eq!(result["file_path"], "/tmp/a.pdf");
        assert_eq!(result["limit"], 2000);
        assert_eq!(result["offset"], 0);
        assert_eq!(result["pages"], "1-2");
        assert!(result.get("thought").is_none());
    }
    #[test]
    fn normalizes_search_bash_and_agent_aliases() {
        assert_eq!(
            serde_json::from_str::<Value>(&sanitize_tool_args(
                "web_search",
                r#"{"queries":[{"q":" hello "}]}"#
            ))
            .unwrap_or(Value::Null)["query"],
            "hello"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&sanitize_tool_args(
                "Bash",
                r#"{"cmd":"ls","thought":"x"}"#
            ))
            .unwrap_or(Value::Null),
            json!({"command":"ls"})
        );
        let agent: Value = serde_json::from_str(&sanitize_tool_args(
            "Agent",
            r#"{"task":"Build robust test suite and fix source"}"#,
        ))
        .unwrap_or(Value::Null);
        assert_eq!(agent["prompt"], "Build robust test suite and fix source");
        assert_eq!(agent["description"], "Build robust test suite and");
    }
    #[test]
    fn unknown_tools_and_malformed_json_remain_unchanged() {
        let raw = "{not json";
        assert_eq!(sanitize_tool_args("unknown", raw), raw);
        let args = r#"{"x":1}"#;
        assert_eq!(sanitize_tool_args("unknown", args), args);
    }
}
