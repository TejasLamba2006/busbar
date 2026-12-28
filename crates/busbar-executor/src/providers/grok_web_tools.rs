//! Grok's client-tool bridge (Go `grok_web_tools*.go`).
//!
//! Grok's web stream exposes four native tool cards (bash / readFile / webSearch / browsePage).
//! When the client declares OpenAI `tools`, the bridge injects a CLIENT_TOOLS manifest into the
//! prompt so Grok can also call arbitrary tools through `<tool_call>` markup, and maps native
//! cards onto the best-matching declared tool by name, description and schema scoring. Both
//! come back to the client as standard OpenAI `tool_calls`.

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use regex::Regex;
use serde_json::{Map, Value, json};

pub(super) type Args = Map<String, Value>;

/// One declared function tool, kept in the shape the client sent it.
#[derive(Clone, Debug, Default)]
pub(super) struct ClientTool {
    pub name: String,
    pub description: String,
    pub parameters: Args,
}

/// What one request's tool state resolves to.
#[derive(Debug, Default)]
pub(super) struct ToolRegistry {
    pub enabled: bool,
    pub tools_by_name: HashMap<String, ClientTool>,
    pub last_user_text: String,
    pub executed_tool_keys: HashSet<String>,
    pub completed_tool_calls: Vec<String>,
}

/// One OpenAI `tool_calls` entry (always `type: function`).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

impl ToolCall {
    pub(super) fn to_json(&self) -> Value {
        json!({"id": self.id, "type": "function", "function": {"name": self.name, "arguments": self.arguments}})
    }
}

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("static pattern"));
    };
}

pattern!(META_TOOL, r"\b(mcp|mcpproxy|upstream|registry|oauth|cache key|token usage|handoff|context management|memory|memories|lsp|language server|plan file|server management|tool discovery)\b");
pattern!(CONTEXT_TOOL, r"\b(ctx_|memory|memories|conversation history|session notes|project memories|context\.db)\b");
pattern!(TERMINAL_NAME, r"\b(bash|shell|terminal|run_command|execute_command|exec|command)\b");
pattern!(TERMINAL_TEXT, r"\b(?:run|execute).{0,24}\b(?:shell|bash|terminal|command)\b|\b(?:shell|bash|terminal)\b");
pattern!(FILE_READ_TEXT, r"\b(read|file|filesystem|open)\b");
pattern!(FILE_NOT_READ, r"\b(write|edit|patch|delete|remove|grep|search|bash|shell|command)\b");
pattern!(URL_FETCH_NAME, r"\b(webfetch|web\.fetch|fetch_url|url_fetch|read_url|browse_page|browsepage)\b");
pattern!(URL_FETCH_TEXT, r"\b(?:fetch|browse|read).{0,32}\b(?:url|uri|web page|page content)\b|\b(?:url|uri|web page|page content).{0,32}\b(?:fetch|browse|read)\b");
pattern!(WEB_SEARCH_TEXT, r"\b(web|internet|exa|browser|browse|serp)\b");
pattern!(SEARCH_FILE, r"\b(glob|grep|search files?|file search|content search)\b");
pattern!(EDIT_WRITE, r"\b(edit|write|patch|modify|apply)\b");
pattern!(AGENT_TASK, r"\b(task|agent|delegate|subagent)\b");
pattern!(HTTP_URL, r"https?://");
// RE2 `\s` is ASCII-only.
pattern!(WHITESPACE, r"[\t\n\x0c\r ]+");

/// Go `fmt.Sprintf("%v", value)` for a decoded JSON value.
pub(super) fn display(value: &Value) -> String {
    match value {
        Value::Null => "<nil>".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 1e21 => format!("{}", float as i128),
            Some(float) => float.to_string(),
            None => number.to_string(),
        },
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            format!("[{}]", items.iter().map(display).collect::<Vec<_>>().join(" "))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let fields: Vec<String> = keys.iter().map(|key| format!("{key}:{}", display(&map[*key]))).collect();
            format!("map[{}]", fields.join(" "))
        }
    }
}

pub(super) fn extract_text_content(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.as_str()),
                Value::Object(object) => object.get("text").and_then(Value::as_str).filter(|text| !text.is_empty()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn last_user_text(messages: &[Value]) -> String {
    messages
        .iter()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
        .map(extract_text_content)
        .unwrap_or_default()
}

fn normalize_like(value: &Value) -> String {
    match value {
        Value::String(text) => WHITESPACE
            .replace_all(text, " ")
            .chars()
            .filter(|ch| !matches!(ch, '"' | '\'' | '`'))
            .collect::<String>()
            .to_lowercase(),
        other => display(other),
    }
}

fn sorted_keys(args: &Args) -> Vec<&String> {
    let mut keys: Vec<&String> = args.keys().collect();
    keys.sort();
    keys
}

/// Identifies an executed call by name plus sorted args, so a replayed card with reordered keys
/// still dedupes.
pub(super) fn semantic_key(name: &str, args: &Args) -> String {
    let parts: Vec<String> = sorted_keys(args)
        .into_iter()
        .map(|key| format!("{key}={}", normalize_like(&args[key])))
        .collect();
    format!("{name}({})", parts.join(","))
}

fn summarize_completed(name: &str, args: &Args) -> String {
    let parts: Vec<String> = sorted_keys(args)
        .into_iter()
        .map(|key| {
            let mut value = display(&args[key]);
            if value.len() > 60 {
                let mut end = 60;
                while !value.is_char_boundary(end) {
                    end -= 1;
                }
                value.truncate(end);
            }
            value
        })
        .collect();
    format!("{name}({})", parts.join(", "))
}

fn executed_state(messages: &[Value]) -> (HashSet<String>, Vec<String>) {
    let mut keys = HashSet::new();
    let mut summaries = Vec::new();
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(calls) = message.get("tool_calls").and_then(Value::as_array) else {
            continue;
        };
        for call in calls {
            let Some(function) = call.get("function").filter(|function| function.is_object()) else {
                continue;
            };
            let name = function.get("name").and_then(Value::as_str).unwrap_or_default();
            let args: Args = function
                .get("arguments")
                .and_then(Value::as_str)
                .and_then(|encoded| serde_json::from_str(encoded).ok())
                .unwrap_or_default();
            keys.insert(semantic_key(name, &args));
            summaries.push(summarize_completed(if name.is_empty() { "tool" } else { name }, &args));
        }
    }
    (keys, summaries)
}

fn forced_tool_choice_name(tool_choice: &Value) -> &str {
    tool_choice
        .pointer("/function/name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn schema_properties(parameters: &Args) -> Args {
    parameters
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn schema_required(parameters: &Args) -> Vec<String> {
    parameters
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(str::to_owned))
        .collect()
}

fn format_args_summary(parameters: &Args) -> String {
    let mut names: Vec<String> = schema_properties(parameters).into_iter().map(|(name, _)| name).collect();
    names.sort();
    let required = schema_required(parameters);
    let mut segments = Vec::new();
    if !names.is_empty() {
        segments.push(format!("args={}", names.join(",")));
    }
    if !required.is_empty() {
        segments.push(format!("required={}", required.join("; ")));
    }
    if segments.is_empty() {
        String::new()
    } else {
        format!(" ({})", segments.join("; "))
    }
}

fn tool_text(tool: &ClientTool) -> String {
    format!("{} {}", tool.name, tool.description).to_lowercase()
}

fn has_any_property(tool: &ClientTool, names: &[&str]) -> bool {
    let properties: HashSet<String> = schema_properties(&tool.parameters)
        .into_iter()
        .map(|(name, _)| name.to_lowercase())
        .collect();
    names.iter().any(|name| properties.contains(&name.to_lowercase()))
}

fn is_meta_tool(tool: &ClientTool) -> bool {
    META_TOOL.is_match(&tool_text(tool))
}

fn is_context_memory_tool(tool: &ClientTool) -> bool {
    CONTEXT_TOOL.is_match(&tool_text(tool))
}

fn is_terminal_tool(tool: &ClientTool) -> bool {
    if is_meta_tool(tool) {
        return false;
    }
    let explicit_name = TERMINAL_NAME.is_match(&tool.name.to_lowercase());
    let explicit_text = TERMINAL_TEXT.is_match(&tool_text(tool));
    explicit_name || (has_any_property(tool, &["command", "cmd", "shell"]) && explicit_text)
}

fn is_file_read_tool(tool: &ClientTool) -> bool {
    let text = tool_text(tool);
    has_any_property(tool, &["filePath", "file_path", "path"])
        && FILE_READ_TEXT.is_match(&text)
        && !FILE_NOT_READ.is_match(&text)
}

fn wants_url_fetch(text: &str) -> bool {
    HTTP_URL.is_match(text)
}

fn is_url_fetch_tool(tool: &ClientTool) -> bool {
    let explicit_name = URL_FETCH_NAME.is_match(&tool.name.to_lowercase());
    let explicit_text = URL_FETCH_TEXT.is_match(&tool_text(tool));
    explicit_name || (!is_meta_tool(tool) && has_any_property(tool, &["url", "uri"]) && explicit_text)
}

fn is_web_search_tool(tool: &ClientTool) -> bool {
    has_any_property(tool, &["query", "search"])
        && WEB_SEARCH_TEXT.is_match(&tool_text(tool))
        && !is_meta_tool(tool)
        && !is_context_memory_tool(tool)
}

/// Reads one request's OpenAI tools into the bridge state.
pub(super) fn build_registry(body: &Value) -> ToolRegistry {
    let messages: &[Value] = body.get("messages").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let (executed_tool_keys, completed_tool_calls) = executed_state(messages);
    let mut registry = ToolRegistry {
        last_user_text: last_user_text(messages),
        executed_tool_keys,
        completed_tool_calls,
        ..ToolRegistry::default()
    };
    let tool_choice = body
        .get("tool_choice")
        .filter(|choice| !choice.is_null())
        .cloned()
        .unwrap_or_else(|| json!("auto"));
    if tool_choice.as_str() == Some("none") {
        return registry;
    }
    let mut function_tools = Vec::new();
    for tool in body.get("tools").and_then(Value::as_array).into_iter().flatten() {
        if tool.get("type").and_then(Value::as_str) != Some("function") {
            continue;
        }
        let Some(function) = tool.get("function").filter(|function| function.is_object()) else {
            continue;
        };
        // A missing name formats as "<nil>"; only real names count.
        let name = function.get("name").map_or_else(|| "<nil>".to_owned(), display);
        let name = name.trim();
        if name.is_empty() || name == "<nil>" {
            continue;
        }
        let mut entry = ClientTool {
            name: name.to_owned(),
            description: String::new(),
            parameters: json!({"type": "object", "properties": {}})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        };
        if let Some(description) = function.get("description").and_then(Value::as_str) {
            entry.description = description.to_owned();
        }
        if let Some(parameters) = function.get("parameters").and_then(Value::as_object) {
            entry.parameters = parameters.clone();
        }
        function_tools.push(entry);
    }
    let forced = forced_tool_choice_name(&tool_choice);
    if !forced.is_empty() {
        let declared = function_tools.into_iter().find(|tool| tool.name == forced);
        registry.tools_by_name.insert(
            forced.to_owned(),
            declared.unwrap_or_else(|| ClientTool { name: forced.to_owned(), ..ClientTool::default() }),
        );
        registry.enabled = true;
        return registry;
    }
    for tool in function_tools {
        registry.tools_by_name.insert(tool.name.clone(), tool);
    }
    registry.enabled = !registry.tools_by_name.is_empty();
    registry
}

fn base_order_score(tool: &ClientTool) -> i32 {
    let text = tool_text(tool);
    if is_url_fetch_tool(tool) {
        90
    } else if is_web_search_tool(tool) {
        85
    } else if is_file_read_tool(tool) {
        75
    } else if is_terminal_tool(tool) {
        70
    } else if SEARCH_FILE.is_match(&text) {
        60
    } else if EDIT_WRITE.is_match(&text) {
        50
    } else if AGENT_TASK.is_match(&text) {
        40
    } else if is_context_memory_tool(tool) {
        20
    } else if is_meta_tool(tool) {
        10
    } else {
        30
    }
}

/// The declared tools in the manifest's priority order.
fn ordered_tools(registry: &ToolRegistry) -> Vec<&ClientTool> {
    let mut tools: Vec<&ClientTool> = registry.tools_by_name.values().collect();
    tools.sort_by(|left, right| {
        base_order_score(right)
            .cmp(&base_order_score(left))
            .then_with(|| left.name.cmp(&right.name))
    });
    tools
}

/// The CLIENT_TOOLS block injected into the prompt so Grok can call caller-runtime tools through
/// markup.
pub(super) fn build_client_tool_manifest(registry: &ToolRegistry, tool_choice: Option<&Value>) -> String {
    if !registry.enabled {
        return String::new();
    }
    let choice = tool_choice.filter(|choice| !choice.is_null()).cloned().unwrap_or_else(|| json!("auto"));
    let mut lines = vec![
        "CLIENT_TOOLS: use this caller-runtime tool list as the tool interface for this request. To call one, respond only with <tool_call>{\"name\":\"exact_tool_name\",\"arguments\":{...}}</tool_call>. After tool results, answer normally.".to_owned(),
        format!("tool_choice={choice}"),
    ];
    if !registry.completed_tool_calls.is_empty() {
        lines.push("completed_tool_calls:".into());
        lines.extend(registry.completed_tool_calls.iter().map(|summary| format!("- {summary}")));
        lines.push("Do not repeat completed tool calls unless a different result is required; use their tool results to answer.".into());
    }
    lines.push("tools (priority order for this request):".into());
    for (index, tool) in ordered_tools(registry).into_iter().enumerate() {
        let mut line = format!("{}. name: {}{}", index + 1, tool.name, format_args_summary(&tool.parameters));
        if !tool.description.is_empty() {
            line.push_str("\n   description: ");
            line.push_str(&tool.description);
        }
        lines.push(line);
    }
    lines.join("\n")
}

/// Parses OpenAI messages into Grok's single-message format, tool-aware: tool results after the
/// last user turn are folded in as caller runtime results, earlier ones dropped, and the manifest
/// closes the prompt.
pub(super) fn build_message(messages: &[Value], registry: &ToolRegistry, tool_choice: Option<&Value>) -> String {
    let manifest = build_client_tool_manifest(registry, tool_choice);
    let last_user_source = messages
        .iter()
        .rposition(|message| message.get("role").and_then(Value::as_str) == Some("user"));
    let mut turns: Vec<(String, String)> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if !message.is_object() {
            continue;
        }
        let role = match message.get("role").and_then(Value::as_str) {
            None | Some("") => "user",
            Some("developer") => "system",
            Some(role) => role,
        };
        // A tool exchange before the last user turn belongs to an earlier turn.
        let before_last_user = last_user_source.is_none_or(|last| index < last);
        let mut content = extract_text_content(message);
        if role == "tool" {
            if before_last_user && last_user_source.is_some() || last_user_source.is_none() && false {
                continue;
            }
            let name = message.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).unwrap_or("unknown_tool");
            let call_id = message.get("tool_call_id").and_then(Value::as_str).filter(|id| !id.is_empty()).unwrap_or("unknown_call");
            content = format!("CLIENT TOOL RESULT from caller runtime for {name} ({call_id}). Use this result to answer; do not call the same tool again:\n{content}");
        } else if role == "assistant"
            && let Some(calls) = message.get("tool_calls").and_then(Value::as_array).filter(|calls| !calls.is_empty())
        {
            if before_last_user && last_user_source.is_some() {
                continue;
            }
            content = [content, format!("Previous assistant tool calls: {}", Value::Array(calls.clone()))].join("\n");
        }
        if content.trim().is_empty() {
            continue;
        }
        turns.push((role.to_owned(), content));
    }
    let last_user = turns.iter().rposition(|(role, _)| role == "user");
    let mut parts: Vec<String> = turns
        .into_iter()
        .enumerate()
        .map(|(index, (role, text))| if Some(index) == last_user { text } else { format!("{role}: {text}") })
        .collect();
    if !manifest.trim().is_empty() {
        parts.push(manifest.trim().to_owned());
    }
    parts.join("\n\n")
}

fn arg_value<'a>(args: &'a Args, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| args.get(*name))
}

/// The first non-blank string among the values.
fn first_string(values: &[Option<&Value>]) -> String {
    values
        .iter()
        .flatten()
        .find_map(|value| value.as_str().filter(|text| !text.trim().is_empty()))
        .map(str::to_owned)
        .unwrap_or_default()
}

fn has_value(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
}

/// Fills a required key the model left out from the values it did send, by the key's
/// conventional meaning.
fn default_required_value(key: &str, args: &Args, intent: &str) -> String {
    let command = first_string(&[arg_value(args, &["command", "cmd", "shell", "input"])]);
    let path = first_string(&[arg_value(args, &["filePath", "file_path", "path", "filename"])]);
    let query = first_string(&[arg_value(args, &["query", "search", "input"])]);
    let url = first_string(&[arg_value(args, &["url", "uri"])]);
    match key.to_lowercase().as_str() {
        "command" | "cmd" => command,
        "filepath" | "file_path" | "path" => path,
        "query" | "search" => query,
        "url" | "uri" => url,
        "input" => first_string(&[arg_value(args, &["query", "url", "command"]), Some(&Value::String(path))]),
        "description" | "reason" => {
            if !command.is_empty() {
                format!("Execute shell command: {command}")
            } else if !path.is_empty() {
                format!("Read file: {path}")
            } else if !url.is_empty() {
                format!("Fetch URL: {url}")
            } else if !query.is_empty() {
                format!("Search: {query}")
            } else {
                format!("Grok Web {intent} tool call")
            }
        }
        _ => String::new(),
    }
}

/// Renames Grok's native-card arguments onto the declared tool's schema and drops keys the schema
/// does not know, so the client's validator accepts the call.
pub(super) fn adapt_arguments(tool_name: &str, args: &Args, registry: &ToolRegistry, intent: &str) -> Args {
    let Some(tool) = registry.tools_by_name.get(tool_name) else {
        return args.clone();
    };
    let properties = schema_properties(&tool.parameters);
    let required = schema_required(&tool.parameters);
    let mut out = args.clone();
    for (dest, first, second) in [
        ("filePath", "filePath", "file_path"),
        ("file_path", "file_path", "filePath"),
        ("path", "path", "filePath"),
        ("query", "query", "search"),
        ("url", "url", "uri"),
        ("uri", "uri", "url"),
        ("input", "input", "query"),
    ] {
        if properties.contains_key(dest) && !has_value(out.get(dest)) {
            let value = first_string(&[arg_value(args, &[first, second])]);
            if !value.is_empty() {
                out.insert(dest.to_owned(), Value::String(value));
            }
        }
    }
    for key in &required {
        if has_value(out.get(key)) {
            continue;
        }
        let value = default_required_value(key, &out, intent);
        if !value.is_empty() {
            out.insert(key.clone(), Value::String(value));
        }
    }
    out.into_iter()
        .filter(|(key, _)| properties.contains_key(key) || required.contains(key))
        .collect()
}

/// Scores one declared tool against a native-card intent.
fn tool_score(tool: &ClientTool, intent: &str, last_user_text: &str) -> i32 {
    static TERMINAL_HINT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"bash|shell|terminal|command|execute|run").expect("static pattern"));
    static NOT_TERMINAL_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"read|search|grep|web|http|browser|context|note|memory").expect("static pattern"));
    static READ_HINT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"read.*file|file.*read|filesystem").expect("static pattern"));
    static NOT_READ: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"write|edit|delete|remove|bash|shell|command").expect("static pattern"));
    static FETCH_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"webfetch|web_fetch|fetch|browse|browse_page|read_url|url_fetch|page").expect("static pattern"));
    static FETCH_TEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"fetch|browse|url|web page|page content|extract.*url|read.*url").expect("static pattern"));
    static SEARCH_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"websearch|web_search|search").expect("static pattern"));
    static SEARCH_HINT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"web.*search|search.*web|internet|browse").expect("static pattern"));
    static NOT_SEARCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"file|bash|shell|command|write|edit").expect("static pattern"));

    let name = tool.name.to_lowercase();
    let text = format!("{name} {}", tool.description.to_lowercase());
    let user_text = last_user_text.to_lowercase();
    let properties: HashSet<String> = schema_properties(&tool.parameters)
        .into_iter()
        .map(|(name, _)| name.to_lowercase())
        .collect();
    let has = |key: &str| properties.contains(key);
    let mut score = 0;
    match intent {
        "bash" => {
            if !is_terminal_tool(tool) {
                score -= 80;
            }
            if name == "bash" {
                score += 100;
            }
            if matches!(name.as_str(), "shell" | "terminal" | "run_command" | "execute_command" | "exec" | "command") {
                score += 80;
            }
            if has("command") || has("cmd") {
                score += 60;
            }
            if TERMINAL_HINT.is_match(&text) {
                score += 25;
            }
            if NOT_TERMINAL_NAME.is_match(&name) {
                score -= 50;
            }
        }
        "readFile" => {
            if !is_file_read_tool(tool) {
                score -= 60;
            }
            if matches!(name.as_str(), "read" | "read_file" | "readfile" | "file_read") {
                score += 100;
            }
            if has("filepath") || has("file_path") || has("path") {
                score += 50;
            }
            if READ_HINT.is_match(&text) {
                score += 25;
            }
            if NOT_READ.is_match(&text) {
                score -= 50;
            }
        }
        "webSearch" | "browsePage" => {
            if is_context_memory_tool(tool) || is_meta_tool(tool) {
                score -= 180;
            }
            if intent == "browsePage" || wants_url_fetch(&user_text) {
                if !is_url_fetch_tool(tool) {
                    score -= 60;
                }
                if FETCH_NAME.is_match(&name) {
                    score += 140;
                }
                if has("url") || has("uri") {
                    score += 90;
                }
                if FETCH_TEXT.is_match(&text) {
                    score += 55;
                }
                if SEARCH_NAME.is_match(&name) && !has("url") && !has("uri") {
                    score -= 80;
                }
            }
            if intent == "webSearch" && !is_web_search_tool(tool) {
                score -= 60;
            }
            if matches!(name.as_str(), "web_search" | "websearch" | "search") {
                score += 100;
            }
            if has("query") || has("search") {
                score += 50;
            }
            if SEARCH_HINT.is_match(&text) {
                score += 25;
            }
            if NOT_SEARCH.is_match(&text) {
                score -= 50;
            }
        }
        _ => {}
    }
    score
}

/// The declared tool that best fits a native-card intent (ties go to the lower name).
fn pick_declared_tool(intent: &str, registry: &ToolRegistry) -> Option<String> {
    let mut names: Vec<&String> = registry.tools_by_name.keys().collect();
    names.sort();
    let mut best: Option<(&String, i32)> = None;
    for name in names {
        let score = tool_score(&registry.tools_by_name[name], intent, &registry.last_user_text);
        if score > 0 && best.is_none_or(|(_, top)| score > top) {
            best = Some((name, score));
        }
    }
    best.map(|(name, _)| name.clone())
}

pub(super) fn call_id() -> String {
    format!("call_{}", uuid::Uuid::new_v4().simple())
}

/// Maps a Grok native toolUsageCard onto a declared client tool; `None` when nothing matches.
pub(super) fn map_native_tool_card(card: &Args, card_id: &str, registry: &ToolRegistry) -> Option<ToolCall> {
    if !registry.enabled {
        return None;
    }
    let card_id = if card_id.is_empty() { call_id() } else { card_id.to_owned() };
    // bash / readFile / webSearch / browsePage, in upstream's order.
    for (names, intent) in [
        (&["bash"][..], "bash"),
        (&["readFile", "read_file"][..], "readFile"),
        (&["webSearch"][..], "webSearch"),
        (&["browsePage", "browse_page"][..], "browsePage"),
    ] {
        for card_name in names {
            let Some(args) = card
                .get(*card_name)
                .and_then(|entry| entry.get("args"))
                .and_then(Value::as_object)
            else {
                continue;
            };
            let Some(name) = pick_declared_tool(intent, registry) else {
                continue;
            };
            let adapted = adapt_arguments(&name, args, registry, intent);
            if registry.executed_tool_keys.contains(&semantic_key(&name, &adapted)) {
                continue;
            }
            return Some(ToolCall {
                id: card_id,
                name,
                arguments: Value::Object(adapted).to_string(),
            });
        }
    }
    None
}

/// Every `<tool_call>…</tool_call>` inner block.
fn find_tag_blocks(text: &str) -> Vec<&str> {
    const OPEN: &str = "<tool_call>";
    const CLOSE: &str = "</tool_call>";
    let mut blocks = Vec::new();
    let mut text = text;
    while let Some(open) = text.find(OPEN) {
        let rest = &text[open + OPEN.len()..];
        let Some(close) = rest.find(CLOSE) else {
            break;
        };
        blocks.push(&rest[..close]);
        text = &rest[close + CLOSE.len()..];
        if !text.contains(OPEN) {
            break;
        }
    }
    blocks
}

/// An arguments object or a raw string.
fn normalize_arbitrary_args(value: Option<&Value>) -> Args {
    match value {
        Some(Value::Object(object)) => object.clone(),
        Some(Value::String(text)) => serde_json::from_str::<Args>(text).unwrap_or_else(|_| {
            let mut wrapped = Args::new();
            wrapped.insert("input".into(), Value::String(text.clone()));
            wrapped
        }),
        _ => Args::new(),
    }
}

/// Extracts `<tool_call>` blocks naming declared tools; `None` when the reply carries none.
pub(super) fn parse_client_tool_call_markup(text: &str, registry: &ToolRegistry) -> Option<Vec<ToolCall>> {
    if !registry.enabled || !text.contains("<tool_call>") {
        return None;
    }
    let mut calls = Vec::new();
    for block in find_tag_blocks(text) {
        let Ok(parsed) = serde_json::from_str::<Args>(block.trim()) else {
            continue;
        };
        let name = parsed.get("name").and_then(Value::as_str).unwrap_or_default().trim();
        if name.is_empty() || !registry.tools_by_name.contains_key(name) {
            continue;
        }
        let args = adapt_arguments(name, &normalize_arbitrary_args(parsed.get("arguments")), registry, "clientTool");
        if registry.executed_tool_keys.contains(&semantic_key(name, &args)) {
            continue;
        }
        let id = parsed
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map_or_else(call_id, str::to_owned);
        calls.push(ToolCall {
            id,
            name: name.to_owned(),
            arguments: Value::Object(args).to_string(),
        });
    }
    (!calls.is_empty()).then_some(calls)
}

/// Whether a `<tool_call>` block may still be streaming in; the flusher holds text back while
/// this is true.
pub(super) fn has_open_tool_call_markup(text: &str) -> bool {
    static OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<tool(?:_call)?$|<tool_call[^>]*$").expect("static pattern"));
    OPEN.is_match(text) || (text.contains("<tool_call>") && !text.contains("</tool_call>"))
}

/// Removes tool-call blocks from content destined back to the client (the non-streaming path).
pub(super) fn strip_tool_call_markup(text: &str) -> String {
    const OPEN: &str = "<tool_call>";
    const CLOSE: &str = "</tool_call>";
    let mut text = text.to_owned();
    while let Some(open) = text.find(OPEN) {
        let rest = &text[open + OPEN.len()..];
        let Some(close) = rest.find(CLOSE) else {
            break;
        };
        text = format!("{}{}", &text[..open], &rest[close + CLOSE.len()..]);
    }
    text.trim().to_owned()
}

#[cfg(test)]
mod go_tests {
    use super::*;
    use serde_json::json;

    const TOOLS: &str = r#"[
        {"type":"function","function":{"name":"web_search","description":"search the web","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}},
        {"type":"function","function":{"name":"bash","description":"run a shell command","parameters":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}}
    ]"#;

    fn body(messages: &str, tools: &str) -> Value {
        json!({"messages":serde_json::from_str::<Value>(messages).unwrap(),"tools":serde_json::from_str::<Value>(tools).unwrap()})
    }

    // go: internal/proxy/executor/grok_web_tools_test.go::TestGrokBuildToolRegistry
    #[test]
    fn grok_build_tool_registry_covers_disabled_forced_and_executed_tools() {
        assert!(!build_registry(&json!({"messages":[]})).enabled);
        let mut none = body(r#"[{"role":"user","content":"hi"}]"#, TOOLS);
        none["tool_choice"] = json!("none");
        assert!(!build_registry(&none).enabled);
        let mut forced = body(r#"[{"role":"user","content":"hi"}]"#, TOOLS);
        forced["tool_choice"] = json!({"type":"function","function":{"name":"bash"}});
        let registry = build_registry(&forced);
        assert!(registry.enabled);
        assert_eq!(registry.tools_by_name.len(), 1);
        assert!(!registry.tools_by_name.contains_key("web_search"));
        let executed = json!({"messages":[{"role":"user","content":"list files"},{"role":"assistant","tool_calls":[{"id":"call-1","function":{"name":"bash","arguments":"{\"command\":\"ls\"}"}}]}],"tools":[]});
        let registry = build_registry(&executed);
        assert!(registry.executed_tool_keys.contains("bash(command=ls)"));
        assert_eq!(registry.completed_tool_calls, ["bash(ls)"]);
    }

    // go: internal/proxy/executor/grok_web_tools_test.go::TestGrokBuildClientToolManifest
    #[test]
    fn grok_build_client_tool_manifest_lists_priority_and_schemas() {
        let registry = build_registry(&body(r#"[{"role":"user","content":"hi"}]"#, TOOLS));
        let manifest = build_client_tool_manifest(&registry, None);
        for expected in ["CLIENT_TOOLS:", "tool_choice=\"auto\"", "tools (priority order for this request):", "1. name: web_search (args=query; required=query)", "2. name: bash (args=command; required=command)"] {
            assert!(manifest.contains(expected), "missing {expected:?}: {manifest}");
        }
    }

    // go: internal/proxy/executor/grok_web_tools_test.go::TestGrokBuildMessageFoldsToolResults
    #[test]
    fn grok_build_message_keeps_current_tool_results_and_drops_stale_results() {
        let mut registry = build_registry(&json!({"tools":[]}));
        registry.enabled = true;
        registry.tools_by_name.insert("web_search".into(), ClientTool { name: "web_search".into(), ..ClientTool::default() });
        let messages = json!([{"role":"user","content":"search go"},{"role":"assistant","tool_calls":[{"id":"c1","function":{"name":"web_search","arguments":"{\"query\":\"go\"}"}}]},{"role":"tool","name":"web_search","tool_call_id":"c1","content":"results here"}]);
        let message = build_message(messages.as_array().unwrap(), &registry, None);
        for expected in ["search go", "Previous assistant tool calls:", "CLIENT TOOL RESULT from caller runtime for web_search (c1)", "results here", "CLIENT_TOOLS:"] {
            assert!(message.contains(expected), "missing {expected:?}: {message}");
        }
        let stale = json!([{"role":"user","content":"search go"},{"role":"tool","name":"web_search","tool_call_id":"c0","content":"stale result"},{"role":"user","content":"summarize"}]);
        assert!(!build_message(stale.as_array().unwrap(), &registry, None).contains("stale result"));
    }

    // go: internal/proxy/executor/grok_web_tools_test.go::TestGrokMapNativeToolCard
    #[test]
    fn grok_map_native_tool_card_maps_and_deduplicates_declared_tool() {
        let registry = build_registry(&body(r#"[{"role":"user","content":"list my files please"}]"#, TOOLS));
        let card = json!({"bash":{"args":{"command":"ls -la"}}});
        let call = map_native_tool_card(card.as_object().unwrap(), "card-9", &registry).unwrap();
        assert_eq!(call.id, "card-9");
        assert_eq!(call.name, "bash");
        assert_eq!(serde_json::from_str::<Value>(&call.arguments).unwrap()["command"], "ls -la");
        let empty = json!({"bash":{"args":{}}});
        assert_eq!(map_native_tool_card(empty.as_object().unwrap(), "card-empty", &registry).unwrap().name, "bash");
        let mut executed = registry;
        executed.executed_tool_keys.insert("bash(command=ls -la)".into());
        assert!(map_native_tool_card(card.as_object().unwrap(), "card-10", &executed).is_none());
    }

    // go: internal/proxy/executor/grok_web_tools_test.go::TestGrokParseClientToolCallMarkup
    #[test]
    fn grok_parse_client_tool_call_markup_accepts_declared_tools_only() {
        let registry = build_registry(&body(r#"[{"role":"user","content":"hi"}]"#, TOOLS));
        let calls = parse_client_tool_call_markup(r#"prefix <tool_call>{"name":"web_search","arguments":{"query":"go gopher"}}</tool_call> suffix"#, &registry).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "web_search");
        assert!(calls[0].id.starts_with("call_"));
        assert_eq!(serde_json::from_str::<Value>(&calls[0].arguments).unwrap()["query"], "go gopher");
        assert!(parse_client_tool_call_markup(r#"<tool_call>{"name":"not_declared","arguments":{}}</tool_call>"#, &registry).is_none());
        assert!(parse_client_tool_call_markup("plain answer", &registry).is_none());
    }

    // go: internal/proxy/executor/grok_web_tools_test.go::TestGrokHasOpenToolCallMarkup
    #[test]
    fn grok_has_open_tool_call_markup_matches_all_table_cases() {
        for (text, expected) in [("plain text", false), ("open <tool", true), ("open <tool_call", true), ("has <tool_call> but no close", true), ("<tool_call>x</tool_call> closed", false)] {
            assert_eq!(has_open_tool_call_markup(text), expected, "{text:?}");
        }
    }

    // go: internal/proxy/executor/grok_web_tools_test.go::TestGrokStripToolCallMarkup
    #[test]
    fn grok_strip_tool_call_markup_removes_tagged_block() {
        assert_eq!(strip_tool_call_markup(r#"before <tool_call>{"name":"x"}</tool_call> after"#), "before  after");
    }
}
