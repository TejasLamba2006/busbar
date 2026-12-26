//! Go `transform_reasoning.go`: assistant `reasoning_content` placeholders and foreign message
//! keys for the providers whose upstream validates messages strictly.

use serde_json::{Map, Value, json};

use crate::marshal_stable::marshal_stable;

/// Standard message fields accepted by OpenAI Chat Completions and compatible upstreams; any
/// foreign key (`reasoning`, `thinking`, `annotations`, ...) is rejected with HTTP 400.
const MESSAGE_KEYS: [&str; 9] = [
    "role",
    "content",
    "name",
    "tool_calls",
    "tool_call_id",
    "function_call",
    "refusal",
    "audio",
    "reasoning_content",
];

#[derive(Clone, Copy, Eq, PartialEq)]
enum Scope {
    None,
    All,
    ToolCalls,
}

fn message_reasoning(message: &Map<String, Value>) -> &str {
    ["reasoning", "thinking", "thought"]
        .into_iter()
        .find_map(|key| {
            message
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        })
        .unwrap_or_default()
}

fn sanitize_message_keys(message: &mut Map<String, Value>) -> bool {
    let before = message.len();
    message.retain(|key, _| MESSAGE_KEYS.contains(&key.as_str()));
    message.len() != before
}

fn normalize_top_level_reasoning(request: &mut Map<String, Value>) -> bool {
    let Some(Value::Object(reasoning)) = request.get("reasoning") else {
        return false;
    };
    let effort = reasoning
        .get("effort")
        .and_then(Value::as_str)
        .filter(|effort| !effort.is_empty())
        .map(str::to_owned);
    if let Some(effort) = effort
        && request.get("reasoning_effort").is_none_or(Value::is_null)
    {
        request.insert("reasoning_effort".into(), json!(effort));
    }
    request.remove("reasoning");
    true
}

/// The `-max`/`-none` catalog ids are the router's own aliases, not wire ids.
fn apply_deepseek_v4_pro_alias(request: &mut Map<String, Value>, model_lower: &str) -> bool {
    let (state, effort) = match model_lower {
        "deepseek-v4-pro-max" => ("enabled", Some("max")),
        "deepseek-v4-pro-none" => ("disabled", None),
        _ => return false,
    };
    request.insert("model".into(), json!("deepseek-v4-pro"));
    request.insert("thinking".into(), json!({"type": state}));
    match effort {
        Some(effort) => request.insert("reasoning_effort".into(), json!(effort)),
        None => request.remove("reasoning_effort"),
    };
    true
}

/// Go `InjectReasoningContent`: assistant messages get a `reasoning_content` (a `" "`
/// placeholder when the client sent none) for opencode, deepseek, commandcode and kimi tool-call
/// turns, and foreign keys are stripped. The body is returned untouched when nothing changed.
pub(crate) fn inject_reasoning_content(body: &[u8], provider: &str) -> Vec<u8> {
    let Ok(Value::Object(mut request)) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if !inject_reasoning_content_into(&mut request, provider) {
        return body.to_vec();
    }
    marshal_stable(&Value::Object(request)).unwrap_or_else(|_| body.to_vec())
}

pub fn inject_reasoning_content_into(request: &mut Map<String, Value>, provider: &str) -> bool {
    let Some(Value::Array(messages)) = request.get("messages") else {
        return false;
    };
    if messages.is_empty() {
        return false;
    }
    let model_lower = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let open_code = matches!(provider, "opencode" | "opencode-go" | "opencode-zen");
    let scope = if provider == "commandcode" || model_lower.contains("deepseek") || open_code {
        Scope::All
    } else if model_lower.starts_with("kimi-") {
        Scope::ToolCalls
    } else {
        Scope::None
    };
    if scope == Scope::None {
        return false;
    }
    let mut changed =
        provider == "deepseek" && apply_deepseek_v4_pro_alias(request, &model_lower);
    changed = normalize_top_level_reasoning(request) || changed;
    if let Some(Value::Array(messages)) = request.get_mut("messages") {
        for message in messages {
            let Value::Object(message) = message else {
                continue;
            };
            if message.get("role").and_then(Value::as_str) != Some("assistant") {
                changed |= sanitize_message_keys(message);
                continue;
            }
            let mut reasoning = message
                .get("reasoning_content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if reasoning.is_empty() {
                reasoning = message_reasoning(message).to_owned();
            }
            changed |= sanitize_message_keys(message);
            if scope == Scope::ToolCalls
                && message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
            {
                continue;
            }
            if reasoning.is_empty() {
                reasoning = " ".into();
            }
            if message
                .get("reasoning_content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                != reasoning
            {
                message.insert("reasoning_content".into(), json!(reasoning));
                changed = true;
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/proxy/executor/deepseek_reasoning_inject_test.go::TestInjectReasoningContent_DeepSeekApiKeyLane
    #[test]
    fn deepseek_reasoning_is_injected_and_replayed_content_survives() {
        let mut request = serde_json::from_value(json!({"model":"deepseek-flash","messages":[{"role":"user","content":"hi","thought":"hidden"},{"role":"assistant","tool_calls":[{"id":"c1"}],"reasoning":" "},{"role":"tool","tool_call_id":"c1","content":"x"},{"role":"assistant","content":"done","reasoning_content":"real"}]})).unwrap();
        inject_reasoning_content_into(&mut request, "deepseek");
        assert!(request["messages"][0].get("reasoning_content").is_none());
        assert!(request["messages"][0].get("thought").is_none());
        assert_eq!(request["messages"][1]["reasoning_content"], " ");
        assert_eq!(request["messages"][3]["reasoning_content"], "real");
    }

    // go: internal/proxy/executor/deepseek_reasoning_inject_test.go::TestInjectReasoningContent_DeepSeekToolHistoryEndingOnTool
    #[test]
    fn deepseek_reasoning_covers_each_assistant_in_tool_history() {
        let mut messages = vec![json!({"role":"user","content":"start"})];
        for index in 0..6 {
            messages.push(json!({"role":"assistant","tool_calls":[{"id":format!("call_{index}")}]}));
            messages.push(json!({"role":"tool","tool_call_id":format!("call_{index}"),"content":"x"}));
        }
        let mut request = serde_json::from_value(json!({"model":"deepseek-flash","messages":messages})).unwrap();
        inject_reasoning_content_into(&mut request, "deepseek");
        for message in request["messages"].as_array().unwrap() {
            if message["role"] == "assistant" { assert_eq!(message["reasoning_content"], " "); }
        }
    }

    // go: internal/proxy/executor/deepseek_reasoning_inject_test.go::TestInjectReasoningContent_DeepSeekV4ProAlias
    // go: internal/proxy/executor/deepseek_reasoning_inject_test.go::TestInjectReasoningContent_DeepSeekAliasNotForOtherProviders
    #[test]
    fn deepseek_v4_pro_aliases_apply_only_to_the_deepseek_provider() {
        for (alias, kind, effort) in [("deepseek-v4-pro-max", "enabled", Some("max")), ("deepseek-v4-pro-none", "disabled", None)] {
            let mut request = serde_json::from_value(json!({"model":alias,"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]})).unwrap();
            inject_reasoning_content_into(&mut request, "deepseek");
            assert_eq!(request["model"], "deepseek-v4-pro");
            assert_eq!(request["thinking"]["type"], kind);
            assert_eq!(request.get("reasoning_effort").and_then(Value::as_str), effort);
        }
        let mut request = serde_json::from_value(json!({"model":"deepseek-v4-pro-max","messages":[{"role":"user","content":"hi"}]})).unwrap();
        assert!(!inject_reasoning_content_into(&mut request, "openrouter"));
        assert_eq!(request["model"], "deepseek-v4-pro-max");
    }
}
