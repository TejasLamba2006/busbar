//! Renders an OpenAI conversation as the single prompt string `/api/v0/chat/completion` accepts
//! (a `prompt` string and no message array), and reads the request switches off the body.

use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::LazyLock;

use super::dsml;
use super::tools;

/// An account-protection bound, not a model one: a transcript no human types at that density is
/// read as volume, and volume is what the account-level enforcement measures.
pub const DEFAULT_MAX_PROMPT_CHARS: usize = 400_000;

/// Bounds the auto-replayed trajectory. Sending only the last user message makes an agent client
/// silently lose the original task after a couple of tool-result turns.
pub const DEFAULT_AUTO_HISTORY_WINDOW: usize = 20;

pub fn max_prompt_chars(conn: &Map<String, Value>) -> usize {
    match conn.get("maxPromptChars") {
        Some(Value::Number(number)) => number
            .as_f64()
            .filter(|value| *value >= 0.0)
            .map(|value| value as usize),
        Some(Value::String(text)) => text.trim().parse::<usize>().ok(),
        _ => None,
    }
    .unwrap_or(DEFAULT_MAX_PROMPT_CHARS)
}

pub fn history_window(conn: &Map<String, Value>) -> usize {
    conn.get("historyWindow")
        .and_then(Value::as_f64)
        .map(|value| value.max(0.0) as usize)
        .unwrap_or(0)
}

/// Keeps the last `limit` bytes of the prompt, cut at a paragraph boundary when one falls early
/// in the dropped head so the recent turns survive whole. Deterministic for a given prompt, which
/// is all the session store's tail logic needs.
pub fn clamp_prompt(prompt: &str, limit: usize) -> String {
    if limit == 0 || prompt.len() <= limit {
        return prompt.to_owned();
    }
    let mut start = prompt.len() - limit;
    while !prompt.is_char_boundary(start) {
        start += 1;
    }
    let head = &prompt[start..];
    match head.find("\n\n") {
        Some(cut) if cut < limit / 2 => head[cut + 2..].to_owned(),
        _ => head.to_owned(),
    }
}

/// The plain text of one message. This format has no image or attachment slot, so only text
/// parts survive.
pub fn message_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => {
            let mut out = String::new();
            for part in parts {
                if part.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = part.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    out.push_str(text);
                    out.push('\n');
                }
            }
            out.trim_end_matches('\n').to_owned()
        }
        _ => String::new(),
    }
}

struct Turn {
    role: &'static str,
    text: String,
}

fn collect_tool_names(calls: Option<&Value>, into: &mut HashMap<String, String>) {
    for call in calls.and_then(Value::as_array).into_iter().flatten() {
        let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
        let name = call
            .pointer("/function/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !id.is_empty() && !name.is_empty() {
            into.insert(id.to_owned(), name.to_owned());
        }
    }
}

/// Renders an assistant turn's tool_calls for the transcript. The web API has no field for tool
/// calls, so the only way the model can know it already made one is to read it back as text; it
/// is what stops an agent loop from repeating the same call every turn.
fn render_tool_calls(calls: Option<&Value>) -> String {
    let lines: Vec<String> = calls
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|call| {
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())?;
            let arguments = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(if arguments.is_empty() {
                format!("[called {name}]")
            } else {
                format!("[called {name} with {arguments}]")
            })
        })
        .collect();
    lines.join("\n")
}

/// Every JSON object in the text that really is a tool call: judged by the object's shape, not
/// the answer's, so a fragment that happens to be JSON but declares no tool stays where it is.
fn find_tool_call_objects(text: &str) -> Vec<String> {
    tools::find_json_objects(text)
        .into_iter()
        .filter(|object| {
            let Ok(Value::Object(call)) = serde_json::from_str::<Value>(object) else {
                return false;
            };
            let named = call
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| !name.is_empty());
            let has_args = ["arguments", "parameters"]
                .iter()
                .any(|key| call.get(*key).is_some_and(|value| !value.is_null()));
            named && has_args
        })
        .collect()
}

/// Records an assistant turn, repairing one the extractor let through as text. A call the client
/// was never given is replayed verbatim otherwise, which teaches the model that markup is how this
/// conversation calls tools: it repeats it every turn, always one step behind. So a recognised
/// call is rendered from tool_calls, and leftover markup is dropped as the scaffolding it is.
fn append_assistant(conversation: &mut Vec<Turn>, text: &str, tool_calls: Option<&Value>) {
    let call = render_tool_calls(tool_calls);
    let mut kept = if dsml::has_dsml(text) {
        dsml::strip_dsml(text)
    } else {
        text.to_owned()
    };
    for called in find_tool_call_objects(&kept) {
        kept = kept.replacen(&called, "", 1).trim().to_owned();
    }
    if !call.is_empty() {
        if !kept.is_empty() {
            conversation.push(Turn {
                role: "assistant",
                text: kept,
            });
        }
        conversation.push(Turn {
            role: "assistant",
            text: call,
        });
        return;
    }
    if !kept.is_empty() {
        conversation.push(Turn {
            role: "assistant",
            text: kept,
        });
        return;
    }
    // Nothing but markup: the turn was a call, and saying so beats leaving a gap the model reads
    // as never having called anything.
    let summary = dsml::markup_call_summary(text);
    if !summary.is_empty() {
        conversation.push(Turn {
            role: "assistant",
            text: summary,
        });
    }
}

fn render_transcript(turns: &[Turn]) -> String {
    turns
        .iter()
        .map(|turn| match turn.role {
            "assistant" => format!("Assistant: {}", turn.text),
            "tool" => format!("Tool result {}", turn.text),
            _ => format!("User: {}", turn.text),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

static MARKDOWN_IMAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[[^\]]*\]\([^)]*\)").expect("static pattern"));

/// Markdown image references have no slot in this prompt format; the model reads the link syntax
/// as noise around the alt text.
pub fn strip_images(text: &str) -> String {
    MARKDOWN_IMAGE.replace_all(text, "").into_owned()
}

/// System prompts lead, the conversation is replayed as a role-tagged transcript when it is
/// genuinely multi-turn, and a single-turn request collapses to just its user message. Tool
/// results have no native slot, so they fold into the transcript as labelled text: without that
/// the model never sees what its tool returned.
///
/// `transcript` forces the role-tagged form even for a single turn and renders the whole
/// conversation untruncated: session persistence needs one conversation to render the same shape
/// from turn to turn, or no turn's prompt extends the previous one.
pub fn messages_to_prompt(messages: &[Value], history_window: usize, transcript: bool) -> String {
    if messages.is_empty() {
        return String::new();
    }
    let mut system_parts: Vec<String> = Vec::new();
    let mut conversation: Vec<Turn> = Vec::new();
    let mut tool_names = HashMap::new();
    let mut last_user = String::new();
    for message in messages {
        let text = message_text(message.get("content")).trim().to_owned();
        let tool_calls = message.get("tool_calls");
        match message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "system" => {
                if !text.is_empty() {
                    system_parts.push(text);
                }
            }
            "user" => {
                if !text.is_empty() {
                    conversation.push(Turn {
                        role: "user",
                        text: text.clone(),
                    });
                }
                last_user = text;
                collect_tool_names(tool_calls, &mut tool_names);
            }
            "assistant" => {
                append_assistant(&mut conversation, &text, tool_calls);
                collect_tool_names(tool_calls, &mut tool_names);
            }
            "tool" => {
                if text.is_empty() {
                    continue;
                }
                let resolved = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .and_then(|id| tool_names.get(id))
                    .filter(|name| !name.is_empty());
                let name = resolved
                    .map(String::as_str)
                    .or_else(|| message.get("name").and_then(Value::as_str))
                    .filter(|name| !name.is_empty())
                    .unwrap_or("tool");
                conversation.push(Turn {
                    role: "tool",
                    text: format!("({name}) {text}"),
                });
            }
            _ => {}
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if !system_parts.is_empty() {
        parts.push(system_parts.join("\n\n"));
    }
    if transcript {
        parts.push(render_transcript(&conversation));
        return strip_images(&parts.join("\n\n"));
    }
    let mut window = history_window;
    if window == 0 && conversation.len() > 1 {
        window = DEFAULT_AUTO_HISTORY_WINDOW;
    }
    if window > 0 && conversation.len() > 1 {
        let recent = &conversation[conversation.len().saturating_sub(window)..];
        parts.push(render_transcript(recent));
    } else if !last_user.is_empty() {
        parts.push(last_user);
    }
    strip_images(&parts.join("\n\n"))
}

// ---- request switches -----------------------------------------------------------------

/// The subset of the inbound body that changes what is sent upstream.
#[derive(Debug, Clone, Default)]
pub struct Envelope {
    pub model: String,
    pub messages: Vec<Value>,
    pub tools: Vec<tools::ToolSpec>,
    pub thinking_enabled: bool,
    /// `thinking` as a bool, or the anthropic-style object (`{"type":"enabled"|"adaptive"|…}`):
    /// an object enables thinking unless its type is "disabled".
    pub thinking: bool,
    pub reasoning_effort: String,
    pub search_enabled: bool,
    pub search: bool,
    pub web_search: bool,
}

impl Envelope {
    pub fn parse(body: &Value) -> Result<Self, String> {
        let flag = |key: &str| body.get(key).and_then(Value::as_bool).unwrap_or(false);
        Ok(Self {
            model: body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            messages: body
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            tools: tools::parse_tools(body.get("tools"))?,
            thinking_enabled: flag("thinking_enabled"),
            thinking: match body.get("thinking") {
                Some(Value::Bool(value)) => *value,
                Some(Value::Object(object)) => !object
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .eq_ignore_ascii_case("disabled"),
                _ => false,
            },
            reasoning_effort: body
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            search_enabled: flag("search_enabled"),
            search: flag("search"),
            web_search: flag("web_search"),
        })
    }
}

/// How a requested model maps onto this upstream's two switches. The web UI exposes one model
/// with two behaviours, and the requested id is where a client's choice survives.
#[derive(Debug, PartialEq, Eq)]
pub struct ModelOptions {
    pub model_type: &'static str,
    pub thinking: bool,
    pub search: bool,
}

pub fn resolve_model_options(model: &str, body: &Envelope) -> ModelOptions {
    let name = model.to_lowercase();
    ModelOptions {
        model_type: if name.contains("pro") || name.contains("expert") {
            "expert"
        } else {
            "default"
        },
        thinking: name.contains("r1")
            || name.contains("think")
            || name.contains("reason")
            || body.thinking_enabled
            || body.thinking
            || !body.reasoning_effort.is_empty(),
        search: name.contains("search") || body.search_enabled || body.search || body.web_search,
    }
}
