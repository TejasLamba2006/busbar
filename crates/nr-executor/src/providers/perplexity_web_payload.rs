use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

static SESSIONS: LazyLock<Mutex<HashMap<String, (String, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// A thread belongs to the account that opened it, so the key starts with the connection.
fn session_key(connection: &str, history: &[Value]) -> String {
    let mut hash = 0x811c9dc5_u32;
    for item in history {
        let role = item.get("role").and_then(Value::as_str).unwrap_or("");
        let content = item.get("content").and_then(Value::as_str).unwrap_or("");
        for byte in format!("{role}:{content}\n").bytes() {
            hash = (hash ^ u32::from(byte)).wrapping_mul(0x01000193);
        }
    }
    format!("{connection}|{hash:08x}")
}

pub(super) fn session_lookup(connection: &str, history: &[Value]) -> Option<String> {
    if history.is_empty() {
        return None;
    }
    let key = session_key(connection, history);
    let mut sessions = SESSIONS.lock().ok()?;
    sessions.retain(|_, (_, at)| at.elapsed() <= Duration::from_secs(3600));
    sessions.get(&key).map(|(backend, _)| backend.clone())
}

pub(super) fn store_session(
    connection: &str,
    history: &[Value],
    current: &str,
    answer: &str,
    backend: Option<String>,
) {
    let Some(backend) = backend else {
        return;
    };
    let mut complete = history.to_vec();
    complete.push(json!({"role":"user","content":current}));
    complete.push(json!({"role":"assistant","content":answer}));
    if let Ok(mut sessions) = SESSIONS.lock() {
        sessions.insert(session_key(connection, &complete), (backend, Instant::now()));
        if sessions.len() > 200
            && let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(key, _)| key.clone())
        {
            sessions.remove(&oldest);
        }
    }
}

pub(super) fn messages(messages: &[Value]) -> (String, Vec<Value>, String) {
    let mut system = String::new();
    let mut history = Vec::new();
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let role = if role == "developer" { "system" } else { role };
        let content = content_text(message.get("content"));
        if content.trim().is_empty() {
            continue;
        }
        match role {
            "system" => {
                system.push_str(&content);
                system.push('\n');
            }
            "user" | "assistant" => history.push(json!({"role":role,"content":content})),
            _ => {}
        }
    }
    let current = if history
        .last()
        .and_then(|item| item.get("role"))
        .and_then(Value::as_str)
        == Some("user")
    {
        history
            .pop()
            .and_then(|item| {
                item.get("content")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    (system, history, current)
}

fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

pub(super) fn query(
    system: &str,
    history: &[Value],
    current: &str,
    tools: Option<&Value>,
    follow_up: bool,
) -> String {
    if follow_up {
        return current.to_owned();
    }
    let mut instructions = String::new();
    let system = system.trim();
    if !system.is_empty() {
        instructions.push_str(system);
        instructions.push('\n');
    }
    if let Some(tools) = tools
        .and_then(Value::as_array)
        .filter(|tools| !tools.is_empty())
    {
        instructions.push_str("Available tools (reference only, cannot invoke):\n");
        for tool in tools {
            let function = tool.get("function").unwrap_or(tool);
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or("unnamed");
            let description = function
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .split('\n')
                .next()
                .unwrap_or("");
            instructions.push_str(&format!(
                "- {name}: {}\n",
                description.chars().take(200).collect::<String>()
            ));
        }
        while instructions.ends_with('\n') {
            instructions.pop();
        }
        instructions.push('\n');
    }
    instructions
        .push_str("You have built-in web search. Answer questions directly using search results.");
    let mut request = serde_json::Map::new();
    request.insert("instructions".into(), json!(instructions));
    if !history.is_empty() {
        request.insert("history".into(), json!(history));
    }
    if !current.is_empty() || history.is_empty() {
        request.insert("query".into(), json!(current));
    }
    let encoded = Value::Object(request).to_string();
    if encoded.len() > 96_000 {
        let start = encoded
            .char_indices()
            .find_map(|(index, _)| (index >= encoded.len() - 96_000).then_some(index))
            .unwrap_or(0);
        encoded[start..].to_owned()
    } else {
        encoded
    }
}

pub(super) fn model(model: &str, thinking: bool) -> (&'static str, String) {
    let model = model.rsplit('/').next().unwrap_or(model);
    match model {
        "pplx-auto" => ("concise", "pplx_pro".into()),
        "pplx-sonar" => ("copilot", "experimental".into()),
        "pplx-gpt" => (
            "copilot",
            if thinking { "gpt54_thinking" } else { "gpt54" }.into(),
        ),
        "pplx-gemini" => ("copilot", "gemini31pro_high".into()),
        "pplx-sonnet" => (
            "copilot",
            if thinking {
                "claude46sonnetthinking"
            } else {
                "claude46sonnet"
            }
            .into(),
        ),
        "pplx-opus" => (
            "copilot",
            if thinking {
                "claude46opusthinking"
            } else {
                "claude46opus"
            }
            .into(),
        ),
        "pplx-nemotron" => ("copilot", "nv_nemotron_3_super".into()),
        _ => match model {
            "gpt-5.5" => (
                "copilot",
                if thinking { "gpt55_thinking" } else { "gpt55" }.into(),
            ),
            "gpt-5.4" => (
                "copilot",
                if thinking { "gpt54_thinking" } else { "gpt54" }.into(),
            ),
            "gpt-5.4-mini" => (
                "copilot",
                if thinking {
                    "gpt54mini_thinking"
                } else {
                    "gpt54mini"
                }
                .into(),
            ),
            "claude-sonnet-4-6" => (
                "copilot",
                if thinking {
                    "claude46sonnetthinking"
                } else {
                    "claude46sonnet"
                }
                .into(),
            ),
            "claude-opus-4-8" => (
                "copilot",
                if thinking {
                    "claude48opusthinking"
                } else {
                    "claude48opus"
                }
                .into(),
            ),
            "gemini-3.1-pro-preview" => ("copilot", "gemini31pro_high".into()),
            "grok-4.20-reasoning" => ("copilot", "grok_420_reasoning".into()),
            "sonar" => ("copilot", "experimental".into()),
            _ => ("copilot", model.to_owned()),
        },
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    // go: internal/proxy/executor/perplexity_web_test.go::TestParsePplxMessages
    #[test]
    fn parses_system_history_and_current_turn() {
        let input = [
            json!({"role":"system","content":"be terse"}),
            json!({"role":"user","content":"first"}),
            json!({"role":"assistant","content":"answer one"}),
            json!({"role":"user","content":[{"type":"text","text":"second"}]}),
        ];
        let (system, history, current) = messages(&input);
        assert!(system.contains("be terse"));
        assert_eq!(history.len(), 2);
        assert_eq!(current, "second");
    }

    // go: internal/proxy/executor/perplexity_web_test.go::TestBuildPplxQueryOnFollowUpIsJustTheQuestion
    #[test]
    fn follow_up_query_contains_only_current_question() {
        assert_eq!(query("sys", &[json!({"role":"user","content":"x"})], "what next", None, true), "what next");
    }
}
