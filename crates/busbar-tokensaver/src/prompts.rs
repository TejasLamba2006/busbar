use crate::prompt_text::{
    ADHD_FULL, ADHD_LITE, CAVEMAN_FULL, CAVEMAN_LITE, CAVEMAN_ULTRA, CAVEMAN_WENYAN,
    CAVEMAN_WENYAN_LITE, CAVEMAN_WENYAN_ULTRA, PONYTAIL_FULL, PONYTAIL_LITE, PONYTAIL_ULTRA,
};
use serde_json::{Map, Value};

pub fn get_adhd_prompt(level: &str) -> &'static str {
    if level == "lite" {
        ADHD_LITE
    } else {
        ADHD_FULL
    }
}
pub fn get_caveman_prompt(level: &str) -> &'static str {
    match level.trim().to_ascii_lowercase().as_str() {
        "lite" => CAVEMAN_LITE,
        "ultra" => CAVEMAN_ULTRA,
        "adhd" => ADHD_FULL,
        "wenyan-lite" => CAVEMAN_WENYAN_LITE,
        "wenyan" | "wenyan-full" => CAVEMAN_WENYAN,
        "wenyan-ultra" => CAVEMAN_WENYAN_ULTRA,
        _ => CAVEMAN_FULL,
    }
}
pub fn get_ponytail_prompt(level: &str) -> &'static str {
    match level {
        "lite" => PONYTAIL_LITE,
        "ultra" => PONYTAIL_ULTRA,
        _ => PONYTAIL_FULL,
    }
}

pub fn inject_system_prompt(body: &mut Value, prompt: &str) -> bool {
    let Some(req) = body.as_object_mut() else {
        return false;
    };
    if req.contains_key("instructions") {
        let Some(instructions) = req
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return false;
        };
        if carries(&instructions, prompt) {
            return false;
        }
        req.insert(
            "instructions".into(),
            Value::String(join(&instructions, prompt)),
        );
        return true;
    }
    if req.get("messages").and_then(Value::as_array).is_some() {
        return inject_chat(req, "messages", prompt);
    }
    if req.get("input").and_then(Value::as_array).is_some() {
        return inject_responses(req, "input", prompt);
    }
    false
}

fn inject_chat(req: &mut Map<String, Value>, key: &str, prompt: &str) -> bool {
    let Some(items) = req.get_mut(key).and_then(Value::as_array_mut) else {
        return false;
    };
    for item in items.iter_mut() {
        let Some(message) = item.as_object_mut() else {
            continue;
        };
        if !matches!(
            message.get("role").and_then(Value::as_str),
            Some("system" | "developer")
        ) {
            continue;
        }
        match message.get("content") {
            Some(Value::String(current)) => {
                if carries(current, prompt) {
                    return false;
                }
                message.insert("content".into(), Value::String(join(current, prompt)));
            }
            Some(Value::Array(blocks)) => {
                if blocks.iter().any(|block| {
                    block
                        .as_object()
                        .and_then(|b| b.get("text"))
                        .and_then(Value::as_str)
                        .is_some_and(|s| carries(s, prompt))
                        || block.as_str().is_some_and(|s| carries(s, prompt))
                }) {
                    return false;
                }
                let mut blocks = blocks.clone();
                blocks.push(serde_json::json!({"type":"text","text":prompt}));
                message.insert("content".into(), Value::Array(blocks));
            }
            _ => {
                message.insert("content".into(), Value::String(prompt.into()));
            }
        }
        return true;
    }
    items.insert(0, serde_json::json!({"role":"system","content":prompt}));
    true
}

fn inject_responses(req: &mut Map<String, Value>, key: &str, prompt: &str) -> bool {
    let Some(items) = req.get_mut(key).and_then(Value::as_array_mut) else {
        return false;
    };
    for item in items.iter_mut() {
        let Some(message) = item.as_object_mut() else {
            continue;
        };
        if message.get("type").and_then(Value::as_str) != Some("message")
            || !matches!(
                message.get("role").and_then(Value::as_str),
                Some("system" | "developer")
            )
        {
            continue;
        }
        let content = message.get("content");
        let carries = content
            .and_then(Value::as_str)
            .is_some_and(|s| carries(s, prompt))
            || content.and_then(Value::as_array).is_some_and(|blocks| {
                blocks.iter().any(|block| {
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|s| carries(s, prompt))
                })
            });
        if carries {
            return false;
        }
        let block = serde_json::json!({"type":"input_text","text":prompt});
        let next = match content {
            Some(Value::String(text)) => {
                vec![serde_json::json!({"type":"input_text","text":text}), block]
            }
            Some(Value::Array(blocks)) => {
                let mut next = blocks.clone();
                next.push(block);
                next
            }
            _ => vec![block],
        };
        message.insert("content".into(), Value::Array(next));
        return true;
    }
    items.insert(0, responses_system(prompt));
    true
}

pub fn inject_system_prompt_claude(body: &mut Value, prompt: &str) -> bool {
    let Some(req) = body.as_object_mut() else {
        return false;
    };
    match req.get("system") {
        Some(Value::String(system)) => {
            if carries(system, prompt) {
                return false;
            }
            req.insert("system".into(), Value::String(join(system, prompt)));
        }
        Some(Value::Array(blocks)) => {
            if blocks.iter().any(|b| {
                b.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|s| carries(s, prompt))
            }) {
                return false;
            }
            let mut blocks = blocks.clone();
            let insertion = blocks
                .iter()
                .rposition(|b| b.get("cache_control").is_some())
                .unwrap_or(blocks.len());
            let insertion = if blocks
                .get(insertion)
                .and_then(|b| b.get("text"))
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("You are Claude Code"))
            {
                insertion + 1
            } else {
                insertion
            };
            blocks.insert(insertion, serde_json::json!({"type":"text","text":prompt}));
            req.insert("system".into(), Value::Array(blocks));
        }
        None | Some(Value::Null) => {
            req.insert("system".into(), Value::String(prompt.into()));
        }
        _ => return false,
    }
    true
}

pub fn inject_prefix(body: &mut Value, text: &str, claude_native: bool) -> bool {
    custom_slot(body, text, claude_native, true)
}
pub fn inject_suffix(body: &mut Value, text: &str, claude_native: bool) -> bool {
    custom_slot(body, text, claude_native, false)
}
fn custom_slot(body: &mut Value, text: &str, claude_native: bool, prefix: bool) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let Some(req) = body.as_object_mut() else {
        return false;
    };
    if claude_native || req.contains_key("system") {
        return custom_claude(req, text, prefix);
    }
    if req.contains_key("instructions") || req.get("input").and_then(Value::as_array).is_some() {
        return custom_responses(req, text, prefix);
    }
    custom_chat(req, text, prefix)
}
fn custom_join(current: &str, text: &str, prefix: bool) -> Option<String> {
    if current.contains(text) {
        return None;
    }
    Some(if current.is_empty() {
        text.into()
    } else if prefix {
        format!("{text}\n\n{current}")
    } else {
        format!("{current}\n\n{text}")
    })
}
fn custom_claude(req: &mut Map<String, Value>, text: &str, prefix: bool) -> bool {
    match req.get("system") {
        Some(Value::String(current)) => {
            let Some(merged) = custom_join(current, text, prefix) else {
                return false;
            };
            req.insert("system".into(), Value::String(merged));
        }
        Some(Value::Array(blocks)) => {
            if blocks.iter().any(|b| {
                b.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.contains(text))
            }) {
                return false;
            }
            let block = serde_json::json!({"type":"text","text":text});
            let mut next = blocks.clone();
            if prefix {
                next.insert(0, block);
            } else {
                next.push(block);
            }
            req.insert("system".into(), Value::Array(next));
        }
        None | Some(Value::Null) => {
            req.insert("system".into(), Value::String(text.into()));
        }
        _ => return false,
    }
    true
}
fn custom_chat(req: &mut Map<String, Value>, text: &str, prefix: bool) -> bool {
    let Some(items) = req.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    let target = if prefix {
        items.iter().position(|item| {
            item.as_object().is_some_and(|m| {
                matches!(
                    m.get("role").and_then(Value::as_str),
                    Some("system" | "developer")
                ) && m.get("content").is_some_and(Value::is_string)
            })
        })
    } else {
        items.iter().rposition(|item| {
            item.as_object().is_some_and(|m| {
                matches!(
                    m.get("role").and_then(Value::as_str),
                    Some("system" | "developer")
                ) && m.get("content").is_some_and(Value::is_string)
            })
        })
    };
    let Some(i) = target else {
        let msg = serde_json::json!({"role":"system","content":text});
        if prefix {
            items.insert(0, msg);
        } else {
            items.push(msg);
        }
        return true;
    };
    if items.iter().any(|item| {
        item.as_object().is_some_and(|m| {
            m.get("content")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains(text))
        })
    }) {
        return false;
    }
    let current = items[i]["content"].as_str().unwrap_or("");
    let Some(merged) = custom_join(current, text, prefix) else {
        return false;
    };
    items[i]["content"] = Value::String(merged);
    true
}
fn custom_responses(req: &mut Map<String, Value>, text: &str, prefix: bool) -> bool {
    if let Some(current) = req
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::to_owned)
    {
        let Some(merged) = custom_join(&current, text, prefix) else {
            return false;
        };
        req.insert("instructions".into(), Value::String(merged));
        return true;
    }
    let Some(items) = req.get_mut("input").and_then(Value::as_array_mut) else {
        return false;
    };
    let is_target = |item: &Value| {
        item.as_object().is_some_and(|message| {
            message.get("type").and_then(Value::as_str) == Some("message")
                && matches!(
                    message.get("role").and_then(Value::as_str),
                    Some("system" | "developer")
                )
        })
    };
    let target = if prefix {
        items.iter().position(is_target)
    } else {
        items.iter().rposition(is_target)
    };
    let block = serde_json::json!({"type":"input_text","text":text});
    let Some(i) = target else {
        let item = responses_system(text);
        if prefix {
            items.insert(0, item)
        } else {
            items.push(item)
        }
        return true;
    };
    let content = &items[i]["content"];
    let carries = content.as_str().is_some_and(|s| s.contains(text))
        || content.as_array().is_some_and(|a| {
            a.iter()
                .any(|b| b["text"].as_str().is_some_and(|s| s.contains(text)))
        });
    if carries {
        return false;
    }
    let mut blocks = match content {
        Value::String(s) => vec![serde_json::json!({"type":"input_text","text":s})],
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    };
    if prefix {
        blocks.insert(0, block)
    } else {
        blocks.push(block)
    }
    items[i]["content"] = Value::Array(blocks);
    true
}
fn responses_system(prompt: &str) -> Value {
    serde_json::json!({"type":"message","role":"system","content":[{"type":"input_text","text":prompt}]})
}
fn carries(text: &str, prompt: &str) -> bool {
    !prompt.is_empty() && (text == prompt || text.split("\n\n").any(|part| part == prompt))
}
fn join(current: &str, prompt: &str) -> String {
    if current.is_empty() {
        prompt.into()
    } else {
        format!("{current}\n\n{prompt}")
    }
}
