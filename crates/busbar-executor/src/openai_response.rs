use serde_json::{Value, json};

pub(crate) fn responses_to_chat(body: &Value) -> Value {
    crate::responses_to_chat(body.get("response").unwrap_or(body))
}

/// Go `normalizeChatTokenFields`: a body declaring both token spellings keeps the explicit
/// `max_completion_tokens`; a body with only one is left alone.
pub(crate) fn normalize_chat_request(body: &Value) -> Value {
    let mut normalized = body.clone();
    if let Some(object) = normalized.as_object_mut()
        && object.contains_key("max_completion_tokens")
    {
        object.remove("max_tokens");
    }
    normalized
}

pub(crate) fn normalize_responses_tool_history(body: &Value) -> Value {
    let mut normalized = body.clone();
    let Some(messages) = normalized.get_mut("messages").and_then(Value::as_array_mut) else {
        return normalized;
    };
    let mut pending = Vec::<String>::new();
    let mut declared = std::collections::HashSet::new();
    let mut keep = vec![true; messages.len()];
    let mut sequence = 0usize;
    for (message_index, message) in messages.iter_mut().enumerate() {
        match message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "assistant" => {
                if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) {
                    for (call_index, call) in calls.iter_mut().enumerate() {
                        let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                        let id = if id.is_empty() {
                            format!("call_{sequence}_{call_index}")
                        } else {
                            id.to_owned()
                        };
                        let id = clamp_call_id(id);
                        if let Some(object) = call.as_object_mut() {
                            object.insert("id".into(), json!(id));
                        }
                        pending.push(id.clone());
                        declared.insert(id);
                    }
                }
                sequence += 1;
            }
            "tool" => {
                let raw_id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let id = if raw_id.is_empty() {
                    if pending.is_empty() {
                        String::new()
                    } else {
                        pending.remove(0)
                    }
                } else {
                    let id = clamp_call_id(raw_id.to_owned());
                    if let Some(index) = pending.iter().position(|pending_id| pending_id == &id) {
                        pending.remove(index);
                    }
                    id
                };
                if id.is_empty() || !declared.contains(&id) {
                    keep[message_index] = false;
                } else if let Some(object) = message.as_object_mut() {
                    object.insert("tool_call_id".into(), json!(id));
                }
            }
            _ => {}
        }
    }
    let mut index = 0usize;
    messages.retain(|_| {
        let retained = keep[index];
        index += 1;
        retained
    });
    normalized
}

fn clamp_call_id(id: String) -> String {
    if id.len() <= 64 {
        return id;
    }
    let mut end = 64;
    while !id.is_char_boundary(end) {
        end -= 1;
    }
    id[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn responses_body_uses_shared_chat_bridge() {
        let response = json!({"id":"r","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hello"}]}]});
        assert_eq!(
            responses_to_chat(&response)["choices"][0]["message"]["content"],
            "hello"
        );
    }

    #[test]
    fn keeps_one_token_spelling_preferring_the_explicit_target() {
        assert_eq!(
            normalize_chat_request(&json!({"max_tokens":12})),
            json!({"max_tokens":12})
        );
        assert_eq!(
            normalize_chat_request(&json!({"max_tokens":12,"max_completion_tokens":8})),
            json!({"max_completion_tokens":8})
        );
    }

    #[test]
    fn repairs_calls_and_drops_orphan_outputs() {
        let normalized = normalize_responses_tool_history(&json!({"messages":[
            {"role":"assistant","tool_calls":[{"id":"x","type":"function","function":{"name":"run","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"missing","content":"orphan"},
            {"role":"tool","tool_call_id":"x","content":"paired"}
        ]}));
        assert_eq!(normalized["messages"].as_array().unwrap().len(), 2);
        assert_eq!(normalized["messages"][1]["tool_call_id"], "x");
    }
}
