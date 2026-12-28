use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const MIN_SIZE: usize = 500;
const MAX_SIZE: usize = 1 << 20;
const PREVIEW_CHARS: usize = 60;

#[derive(Clone)]
struct Origin {
    index: usize,
    preview: String,
}

pub(super) fn apply(body: &mut Value) -> bool {
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    let key = if object.contains_key("messages") {
        "messages"
    } else if object.contains_key("input") {
        "input"
    } else {
        return false;
    };
    let Some(items) = object.get_mut(key).and_then(Value::as_array_mut) else {
        return false;
    };

    let mut names = HashMap::new();
    for item in items.iter() {
        index_calls(item, &mut names);
    }
    let mut first = HashMap::<String, Origin>::new();
    let mut changed = false;
    for (index, item) in items.iter_mut().enumerate() {
        let (name, id, field) =
            if item.get("type").and_then(Value::as_str) == Some("function_call_output") {
                (
                    item.get("name").and_then(Value::as_str),
                    item.get("call_id").and_then(Value::as_str),
                    "output",
                )
            } else if item.get("role").and_then(Value::as_str) == Some("tool") {
                (
                    item.get("name").and_then(Value::as_str),
                    item.get("tool_call_id").and_then(Value::as_str),
                    "content",
                )
            } else {
                (None, None, "")
            };
        if !field.is_empty() {
            let name = name
                .filter(|s| !s.is_empty())
                .or_else(|| id.and_then(|id| names.get(id).map(String::as_str)))
                .unwrap_or("")
                .to_owned();
            let error = item_error(item);
            if let Some(value) = item.get_mut(field) {
                changed |= dedup_field(error, &name, value, index, &mut first);
            }
            continue;
        }
        if let Some(parts) = item.get_mut("content").and_then(Value::as_array_mut) {
            for part in parts {
                if part.get("type").and_then(Value::as_str) != Some("tool_result") {
                    continue;
                }
                let name = part
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        part.get("tool_use_id")
                            .and_then(Value::as_str)
                            .and_then(|id| names.get(id).map(String::as_str))
                    })
                    .unwrap_or("")
                    .to_owned();
                let error = item_error(part);
                for field in ["text", "content"] {
                    if let Some(value) = part.get_mut(field) {
                        changed |= dedup_field(error, &name, value, index, &mut first);
                    }
                }
            }
        }
    }
    changed
}

fn item_error(item: &Value) -> bool {
    item.get("is_error").and_then(Value::as_bool) == Some(true)
        || item.get("isError").and_then(Value::as_bool) == Some(true)
        || item
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("error"))
        || ["content", "output", "text"].iter().any(|key| {
            item.get(*key).and_then(Value::as_str).is_some_and(|text| {
                ["Error:", "Exception:", "Traceback (most recent call last):"]
                    .iter()
                    .any(|prefix| text.trim().starts_with(prefix))
            })
        })
}

fn dedup_field(
    is_error: bool,
    name: &str,
    value: &mut Value,
    index: usize,
    first: &mut HashMap<String, Origin>,
) -> bool {
    if is_error || super::protected(name) {
        return false;
    }
    if let Some(text) = value.as_str().map(str::to_owned) {
        return dedup_string(&text, value, index, first);
    }
    let Some(parts) = value.as_array_mut() else {
        return false;
    };
    let mut changed = false;
    for part in parts {
        if !matches!(
            part.get("type").and_then(Value::as_str),
            Some("text" | "input_text")
        ) {
            continue;
        }
        if let Some(text) = part.get("text").and_then(Value::as_str).map(str::to_owned)
            && let Some(slot) = part.get_mut("text")
        {
            changed |= dedup_string(&text, slot, index, first);
        }
    }
    changed
}

fn dedup_string(
    text: &str,
    value: &mut Value,
    index: usize,
    first: &mut HashMap<String, Origin>,
) -> bool {
    if !(MIN_SIZE..=MAX_SIZE).contains(&text.len()) {
        return false;
    }
    let hash = format!("{:x}", Sha256::digest(text.as_bytes()));
    let Some(origin) = first.get(&hash) else {
        first.insert(
            hash,
            Origin {
                index,
                preview: preview(text),
            },
        );
        return false;
    };
    let stub = format!(
        "[duplicate tool output — identical to the result {} message(s) earlier in this conversation; size {} bytes, sha256 {}; first copy began: {:?}]",
        index - origin.index,
        text.len(),
        &hash[..12],
        origin.preview
    );
    if stub.len() >= text.len() / 2 {
        return false;
    }
    *value = Value::String(stub);
    true
}

fn preview(text: &str) -> String {
    let line = text.trim().split('\n').next().unwrap_or("").trim();
    let mut chars = line.chars();
    let preview = chars.by_ref().take(PREVIEW_CHARS).collect::<String>();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

fn index_calls(item: &Value, names: &mut HashMap<String, String>) {
    if let Some(calls) = item.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            if let Some(function) = call.get("function") {
                index_one(
                    call.get("id").and_then(Value::as_str),
                    function.get("name").and_then(Value::as_str),
                    names,
                );
            }
        }
    }
    if item.get("type").and_then(Value::as_str) == Some("function_call") {
        index_one(
            item.get("call_id").and_then(Value::as_str),
            item.get("name").and_then(Value::as_str),
            names,
        );
    }
    if let Some(parts) = item.get("content").and_then(Value::as_array) {
        for part in parts
            .iter()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("tool_use"))
        {
            index_one(
                part.get("id").and_then(Value::as_str),
                part.get("name").and_then(Value::as_str),
                names,
            );
        }
    }
}

fn index_one(id: Option<&str>, name: Option<&str>, names: &mut HashMap<String, String>) {
    if let (Some(id), Some(name)) = (id.filter(|s| !s.is_empty()), name.filter(|s| !s.is_empty())) {
        names.insert(id.to_owned(), name.to_owned());
    }
}
