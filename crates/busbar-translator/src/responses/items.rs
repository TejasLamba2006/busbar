//! Responses input normalization and item-to-message conversion.
use super::{content::convert_content, namespaces::{Namespaces, namespace_of}};
use serde_json::{Value, json};

/// Normalize string or array input into Responses items.
pub(super) fn normalize_input(input: &Value) -> Option<Vec<Value>> {
    const EMPTY: &str = "...";
    match input {
        Value::String(text) => Some(vec![
            json!({"type":"message","role":"user","content":[{"type":"input_text","text":if text.trim().is_empty(){EMPTY}else{text}}]}),
        ]),
        Value::Array(items) if items.is_empty() => Some(vec![
            json!({"type":"message","role":"user","content":[{"type":"input_text","text":EMPTY}]}),
        ]),
        Value::Array(items) => Some(items.clone()),
        _ => None,
    }
}

/// The tools declared inside the input.
pub(super) fn additional_tools(items: &[Value]) -> impl Iterator<Item = Value> {
    items
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("additional_tools"))
        .filter_map(|item| item.get("tools").and_then(Value::as_array))
        .flatten()
        .cloned()
}

/// Convert Responses items into Chat messages and the custom tool names they call.
pub(super) fn convert_items(
    items: &[Value],
    instructions: Option<&Value>,
    namespaces: &Namespaces,
) -> (Vec<Value>, Vec<String>) {
    let mut messages = Vec::new();
    if let Some(text) = instructions.filter(|v| !v.is_null() && *v != "") {
        messages.push(json!({"role":"system","content":text}));
    }
    let (mut reasoning, mut encrypted) = (String::new(), String::new());
    let mut assistant = None;
    let mut custom = Vec::new();
    for item in items {
        let kind = item
            .get("type")
            .and_then(Value::as_str)
            .or_else(|| item.get("role").map(|_| "message"))
            .unwrap_or("");
        match kind {
            "reasoning" => {
                let mut visible: Vec<&str> = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .filter(|s| !s.is_empty())
                    .collect();
                if visible.is_empty() {
                    visible.extend(
                        item.get("content")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|p| p.get("text").and_then(Value::as_str))
                            .filter(|s| !s.is_empty()),
                    );
                }
                let joined = visible.join("\n");
                if !joined.is_empty() {
                    if !reasoning.is_empty() {
                        reasoning.push('\n');
                    }
                    reasoning.push_str(&joined);
                }
                if let Some(blob) = item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    encrypted = blob.into();
                }
            }
            "message" => {
                flush(&mut assistant, &mut messages);
                let role = item.get("role").and_then(Value::as_str).unwrap_or("");
                let mut message = json!({"role":role,"content":convert_content(item.get("content").unwrap_or(&Value::Null))});
                if role == "assistant" {
                    attach(&mut message, &mut reasoning, &mut encrypted);
                } else {
                    reasoning.clear();
                    encrypted.clear();
                }
                messages.push(message);
            }
            "function_call" | "custom_tool_call" => {
                if assistant.is_none() {
                    let mut message = json!({"role":"assistant","content":null,"tool_calls":[]});
                    attach(&mut message, &mut reasoning, &mut encrypted);
                    assistant = Some(message);
                }
                let raw = item.get("name").and_then(Value::as_str).unwrap_or("");
                let name = raw.strip_prefix("functions.").unwrap_or(raw);
                let namespace = namespace_of(item, "namespace");
                let name = namespace.and_then(|own| namespaces.wire(&own, name)).unwrap_or(name);
                if name.trim().is_empty() {
                    continue;
                }
                if (kind == "custom_tool_call" || raw.starts_with("functions."))
                    && !custom.iter().any(|v| v == name)
                {
                    custom.push(name.into());
                }
                let args = if kind == "custom_tool_call" {
                    let value = item.get("input").cloned().unwrap_or(json!(""));
                    match value {
                        Value::String(s) => json!({"input":s}).to_string(),
                        Value::Null => json!({"input":""}).to_string(),
                        v => v.to_string(),
                    }
                } else {
                    item.get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into()
                };
                if let Some(calls) = assistant
                    .as_mut()
                    .and_then(|v| v.get_mut("tool_calls"))
                    .and_then(Value::as_array_mut)
                {
                    calls.push(json!({"id":item.get("call_id").and_then(Value::as_str).unwrap_or(""),"type":"function","function":{"name":name,"arguments":args}}));
                }
            }
            "function_call_output" | "custom_tool_call_output" => {
                flush(&mut assistant, &mut messages);
                let output = item.get("output").unwrap_or(&Value::Null);
                let content = match output {
                    Value::String(_) => output.clone(),
                    Value::Null => json!(""),
                    _ => json!(serde_json::to_string(output).unwrap_or_default()),
                };
                messages.push(json!({"role":"tool","tool_call_id":item.get("call_id").and_then(Value::as_str).unwrap_or(""),"content":content}));
            }
            _ => {}
        }
    }
    flush(&mut assistant, &mut messages);
    (messages, custom)
}
fn attach(message: &mut Value, reasoning: &mut String, encrypted: &mut String) {
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(std::mem::take(reasoning));
    }
    if !encrypted.is_empty() {
        message["encrypted_content"] = json!(std::mem::take(encrypted));
    }
}
fn flush(assistant: &mut Option<Value>, messages: &mut Vec<Value>) {
    if let Some(message) = assistant.take() {
        messages.push(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalizes_empty_and_string_input() {
        assert_eq!(
            normalize_input(&json!("  ")).unwrap()[0]["content"][0]["text"],
            "..."
        );
        assert_eq!(normalize_input(&json!([])).unwrap().len(), 1);
    }
    #[test]
    fn adjacent_calls_share_assistant_message_and_reasoning_attaches() {
        let items = vec![
            json!({"type":"reasoning","summary":[{"text":"think"}]}),
            json!({"type":"function_call","name":"f","call_id":"c","arguments":"{}"}),
            json!({"type":"function_call","name":"g","call_id":"d","arguments":"{}"}),
        ];
        let (m, _) = convert_items(&items, None, &Namespaces::default());
        assert_eq!(m.len(), 1);
        assert_eq!(m[0]["reasoning_content"], "think");
        assert_eq!(m[0]["tool_calls"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn request_input_and_role_conversion_match_go_cases() {
        let input = normalize_input(&json!("hello there")).unwrap();
        let (messages, _) = convert_items(&input, None, &Namespaces::default());
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"][0]["type"], "text");
        assert_eq!(messages[0]["content"][0]["text"], "hello there");

        let input = normalize_input(&json!([{"type":"message","role":"user","content":[
            {"type":"input_text","text":"describe"},
            {"type":"output_text","text":"(echo)"},
            {"type":"input_image","image_url":"https://example.com/a.png","detail":"high"},
            {"type":"input_audio","input_audio":{"data":"zzz"}}
        ]}]))
        .unwrap();
        let (messages, _) = convert_items(&input, None, &Namespaces::default());
        assert_eq!(
            messages[0]["content"][0],
            json!({"type":"text","text":"describe"})
        );
        assert_eq!(
            messages[0]["content"][1],
            json!({"type":"text","text":"(echo)"})
        );
        assert_eq!(
            messages[0]["content"][2],
            json!({"type":"image_url","image_url":{"url":"https://example.com/a.png","detail":"high"}})
        );
        assert_eq!(messages[0]["content"][3]["type"], "input_audio");

        let input =
            normalize_input(&json!([{"type":"message","role":"user","content":"plain"}])).unwrap();
        let (messages, _) = convert_items(&input, None, &Namespaces::default());
        assert_eq!(messages[0]["content"], "plain");
    }

    #[test]
    fn reasoning_only_attaches_to_next_assistant_and_joins_summaries() {
        let items = normalize_input(&json!([
            {"type":"reasoning","summary":[{"type":"summary_text","text":"first"}],"encrypted_content":"blob"},
            {"type":"reasoning","summary":[{"type":"summary_text","text":"second"}]},
            {"type":"message","role":"assistant","content":"answer"}
        ])).unwrap();
        let (messages, _) = convert_items(&items, None, &Namespaces::default());
        assert_eq!(messages[0]["reasoning_content"], "first\nsecond");
        assert_eq!(messages[0]["encrypted_content"], "blob");

        let items = normalize_input(&json!([
            {"type":"reasoning","summary":[{"text":"private"}]},
            {"type":"message","role":"user","content":"next question"}
        ]))
        .unwrap();
        let (messages, _) = convert_items(&items, None, &Namespaces::default());
        assert_eq!(messages[0]["role"], "user");
        assert!(messages[0].get("reasoning_content").is_none());

        let items = normalize_input(&json!([
            {"type":"reasoning","encrypted_content":"continuity"},
            {"type":"message","role":"assistant","content":"answer"}
        ]))
        .unwrap();
        let (messages, _) = convert_items(&items, None, &Namespaces::default());
        assert!(messages[0].get("reasoning_content").is_none());
        assert_eq!(messages[0]["encrypted_content"], "continuity");
    }

    #[test]
    fn function_call_items_and_results_match_go_cases() {
        let input = normalize_input(&json!([
            {"type":"function_call","call_id":"c1","name":"alpha","arguments":"{}"},
            {"type":"function_call","call_id":"c2","name":"beta","arguments":"{\"x\":1}"}
        ]))
        .unwrap();
        let (messages, _) = convert_items(&input, None, &Namespaces::default());
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "assistant");
        assert_eq!(messages[0]["tool_calls"][0]["id"], "c1");
        assert_eq!(messages[0]["tool_calls"][0]["function"]["name"], "alpha");
        assert_eq!(messages[0]["tool_calls"][0]["function"]["arguments"], "{}");
        assert_eq!(messages[0]["tool_calls"][1]["id"], "c2");

        let input = normalize_input(&json!([
            {"type":"function_call","call_id":"c1","name":"alpha","arguments":"{}"},
            {"type":"function_call_output","call_id":"c1","output":"42"}
        ]))
        .unwrap();
        let (messages, _) = convert_items(&input, None, &Namespaces::default());
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1]["role"], "tool");
        assert_eq!(messages[1]["tool_call_id"], "c1");
        assert_eq!(messages[1]["content"], "42");

        let input = normalize_input(
            &json!([{"type":"function_call_output","call_id":"c1","output":{"ok":true}}]),
        )
        .unwrap();
        let (messages, _) = convert_items(&input, None, &Namespaces::default());
        assert_eq!(messages[0]["content"], r#"{"ok":true}"#);
    }

    #[test]
    fn skips_nameless_calls_and_preserves_unknown_content() {
        let input = normalize_input(
            &json!([{"type":"function_call","call_id":"c1","name":"  ","arguments":"{}"}]),
        )
        .unwrap();
        let (messages, _) = convert_items(&input, None, &Namespaces::default());
        assert_eq!(messages[0]["tool_calls"], json!([]));
        assert_eq!(
            convert_content(&json!([{"type":"input_image","file_id":"file_123"}]))[0],
            json!({"type":"image_url","image_url":{"url":"file_123","detail":"auto"}})
        );
    }
}
