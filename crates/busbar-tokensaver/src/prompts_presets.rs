use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptPair {
    pub user: String,
    pub assistant: String,
}

pub fn inject_prompt_pairs(body: &mut Value, pairs: &[PromptPair], claude_native: bool) -> bool {
    if pairs.is_empty() {
        return false;
    }
    let Some(req) = body.as_object_mut() else {
        return false;
    };
    if req.contains_key("previous_response_id") || req.contains_key("conversation") {
        return false;
    }
    let key = if claude_native || req.contains_key("system") {
        "messages"
    } else if req.get("input").and_then(Value::as_array).is_some() {
        "input"
    } else if req.get("messages").and_then(Value::as_array).is_some() {
        "messages"
    } else {
        return false;
    };
    prepend(req, key, pairs)
}

fn prepend(req: &mut Map<String, Value>, key: &str, pairs: &[PromptPair]) -> bool {
    let Some(items) = req.get_mut(key).and_then(Value::as_array_mut) else {
        return false;
    };
    let start = items
        .iter()
        .take_while(|item| {
            matches!(
                item.get("role").and_then(Value::as_str),
                Some("system" | "developer")
            )
        })
        .count();
    if start >= items.len() || is_tool_result(&items[start]) {
        return false;
    }
    let responses = key == "input";
    let turns = pairs
        .iter()
        .flat_map(|pair| {
            [
                turn(responses, "user", &pair.user),
                turn(responses, "assistant", &pair.assistant),
            ]
        })
        .collect::<Vec<_>>();
    if begins_with_pairs(&items[start..], &turns) {
        return false;
    }
    let mut next = Vec::with_capacity(items.len() + turns.len());
    next.extend_from_slice(&items[..start]);
    next.extend(turns);
    next.extend_from_slice(&items[start..]);
    *items = next;
    true
}

fn turn(responses: bool, role: &str, text: &str) -> Value {
    if responses {
        let block_type = if role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        serde_json::json!({"type":"message","role":role,"content":[{"type":block_type,"text":text}]})
    } else {
        serde_json::json!({"role":role,"content":text})
    }
}

fn begins_with_pairs(actual: &[Value], expected: &[Value]) -> bool {
    actual.len() >= expected.len()
        && expected.iter().enumerate().all(|(index, wanted)| {
            actual[index].get("role") == wanted.get("role")
                && text_of(&actual[index]) == text_of(wanted)
        })
}

fn text_of(item: &Value) -> Option<&str> {
    item.get("content").and_then(Value::as_str).or_else(|| {
        item.get("content")
            .and_then(Value::as_array)
            .and_then(|blocks| {
                (blocks.len() == 1)
                    .then(|| blocks[0].get("text").and_then(Value::as_str))
                    .flatten()
            })
    })
}

fn is_tool_result(item: &Value) -> bool {
    matches!(
        item.get("role").and_then(Value::as_str),
        Some("tool" | "function")
    ) || matches!(
        item.get("type").and_then(Value::as_str),
        Some("function_call_output" | "custom_tool_call_output")
    ) || item
        .get("content")
        .and_then(Value::as_array)
        .and_then(|blocks| blocks.first())
        .and_then(|block| block.get("type"))
        .and_then(Value::as_str)
        == Some("tool_result")
}
