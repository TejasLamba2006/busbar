//! Claude Messages request cleanup before forwarding to Anthropic.

use crate::thinking::budget_for_level;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

const FOREIGN_MESSAGE_KEYS: &[&str] = &[
    "reasoning_content",
    "output_config",
    "tool_calls",
    "function_call",
    "reasoning",
];

const PLACEHOLDER: &str = "Continue.";
static CLAUDE_VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)haiku[-._]?(\d+)|(?:^|[^0-9.])(\d+)(?:[-._]\d+)?[-._]?haiku").unwrap()
});
/// Sonnet and Opus: `sonnet-4-5`, `opus-4.1`, and the older `3-5-sonnet`. A date is no version.
static SONNET_OPUS_VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:sonnet|opus)[-._](\d{1,2})(?:[-._](\d{1,2}))?(?:$|[^\d])|(?:^|[^\d.])(\d)(?:[-._](\d))?[-._](?:sonnet|opus)").unwrap()
});

/// Adaptive thinking starts with Haiku 5 and with Sonnet and Opus 4.6; older models answer 400.
pub fn is_adaptive_thinking_unsupported(model: &str) -> bool {
    if !model.to_ascii_lowercase().contains("haiku") {
        return SONNET_OPUS_VERSION.captures(model).is_some_and(|captures| {
            let part = |newer, older| {
                captures
                    .get(newer)
                    .or_else(|| captures.get(older))
                    .and_then(|value| value.as_str().parse::<u32>().ok())
            };
            part(1, 3).is_some_and(|major| (major, part(2, 4).unwrap_or(0)) < (4, 6))
        });
    }
    let Some(captures) = CLAUDE_VERSION.captures(model) else {
        return true;
    };
    let major = captures
        .get(1)
        .or_else(|| captures.get(2))
        .and_then(|value| value.as_str().parse::<u32>().ok());
    major.is_none_or(|major| major < 5)
}

/// Removes Claude-incompatible blocks and message fields, repairing invalid assistant tails.
pub fn sanitize_request(body: &Value, prefill: bool) -> Value {
    sanitize_request_for_model(
        body,
        prefill,
        body.get("model")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
}

pub fn sanitize_request_for_model(body: &Value, prefill: bool, target_model: &str) -> Value {
    let Some(source) = body.get("messages").and_then(Value::as_array) else {
        return body.clone();
    };
    let mut result = body.clone();
    let mut messages = Vec::with_capacity(source.len() + 1);
    let mut dropped_ids = Vec::new();
    for raw in source {
        if !raw.is_object() {
            messages.push(raw.clone());
            continue;
        }
        let mut message = raw.clone();
        let Some(fields) = message.as_object_mut() else {
            messages.push(raw.clone());
            continue;
        };
        for key in FOREIGN_MESSAGE_KEYS {
            fields.remove(*key);
        }
        if let Some(content) = fields.get_mut("content") {
            let blocks = match content {
                Value::Object(_) => Some(vec![content.clone()]),
                Value::Array(blocks) => Some(blocks.clone()),
                _ => None,
            };
            if let Some(blocks) = blocks {
                let mut kept = Vec::with_capacity(blocks.len());
                for mut block in blocks {
                    let Some(item) = block.as_object_mut() else {
                        kept.push(block);
                        continue;
                    };
                    let typ = item
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    if typ == "server_tool_use"
                        && !valid_server_tool_id(
                            item.get("id").and_then(Value::as_str).unwrap_or_default(),
                        )
                    {
                        dropped_ids.push(
                            item.get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        );
                        continue;
                    }
                    if typ == "text"
                        && item
                            .get("text")
                            .and_then(Value::as_str)
                            .is_none_or(|text| text.trim().is_empty())
                    {
                        continue;
                    }
                    if typ == "thinking"
                        && !crate::claude::signature::is_valid_claude_signature(
                            item.get("signature")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        )
                    {
                        continue;
                    }
                    if typ != "tool_use" {
                        item.remove("caller");
                    }
                    if typ == "tool_result"
                        && let Some(parts) = item.get_mut("content").and_then(Value::as_array_mut)
                    {
                        for part in parts {
                            if let Some(part) = part.as_object_mut() {
                                part.remove("caller");
                            }
                        }
                    }
                    kept.push(block);
                }
                *content = Value::Array(kept);
            }
        }
        messages.push(message);
    }
    if !dropped_ids.is_empty() {
        for message in &mut messages {
            if let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) {
                blocks.retain(|block| {
                    !(matches!(
                        block.get("type").and_then(Value::as_str),
                        Some("tool_result" | "web_search_tool_result")
                    ) && block
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| dropped_ids.iter().any(|dropped| dropped == id)))
                });
            }
        }
    }
    sanitize_tool_ids(&mut messages);
    result["messages"] = Value::Array(messages.clone());
    let model = result
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .or_else(|| (!target_model.is_empty()).then_some(target_model))
        .unwrap_or_default()
        .to_owned();
    let provider = result
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    crate::claude::request_system_turns::lift_mid_array_system_turns(
        &mut result,
        &model,
        &provider,
    );
    messages = result["messages"].as_array().cloned().unwrap_or_default();
    messages = crate::claude::trailing::drop_non_contentful_messages(&messages, prefill);
    if prefill {
        crate::claude::trailing::normalize_final_assistant_whitespace(&mut messages);
    }
    result = crate::claude::request_utils::drop_claude_code_identity(&result);
    result["messages"] = Value::Array(messages);
    if is_adaptive_thinking_unsupported(&model) {
        spell_out_adaptive_thinking(&mut result, &provider, &model);
    }
    result
}

/// Turns the effort of an adaptive request into the thinking budget an older model takes. Anthropic
/// refuses a budget that is not below the answer limit, and a limit above the model's own.
fn spell_out_adaptive_thinking(request: &mut Value, provider: &str, model: &str) {
    let mut effort = None;
    if let Some(config) = request.get_mut("output_config").and_then(Value::as_object_mut) {
        effort = config.remove("effort");
        if config.is_empty() {
            request.as_object_mut().unwrap().remove("output_config");
        }
    }
    if request.pointer("/thinking/type").and_then(Value::as_str) != Some("adaptive") {
        return;
    }
    let effort = effort.as_ref().and_then(Value::as_str).unwrap_or("high").to_ascii_lowercase();
    if matches!(effort.as_str(), "none" | "off") {
        request["thinking"] = json!({"type":"disabled"});
        return;
    }
    let ceiling = i64::from(busbar_providers::caps::default_claude_max_tokens(provider, model));
    let budget = budget_for_level(&effort).clamp(1_024, (ceiling - 1_024).max(1_024));
    request["thinking"]["type"] = json!("enabled");
    request["thinking"]["budget_tokens"] = json!(budget);
    if request.get("max_tokens").and_then(Value::as_i64).is_none_or(|limit| limit < budget + 1_024) {
        request["max_tokens"] = json!(budget + 1_024);
    }
}

pub fn ensure_trailing_user_turn(body: &Value, prefill: bool) -> Value {
    if prefill {
        return body.clone();
    }
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return body.clone();
    };
    let last = messages.last();
    let role = last
        .and_then(|message| message.get("role"))
        .and_then(Value::as_str);
    let empty_user_tail = role == Some("user")
        && last
            .and_then(|message| message.get("content"))
            .is_none_or(|content| match content {
                Value::String(text) => text.trim().is_empty(),
                Value::Array(blocks) => blocks.is_empty(),
                Value::Null => true,
                _ => false,
            });
    if role != Some("assistant") && !empty_user_tail {
        return body.clone();
    }
    let mut result = body.clone();
    if empty_user_tail {
        if let Some(tail) = result["messages"]
            .as_array_mut()
            .and_then(|messages| messages.last_mut())
        {
            tail["content"] = json!([{"type":"text","text":PLACEHOLDER}]);
        }
    } else if let Some(messages) = result["messages"].as_array_mut() {
        messages.push(json!({"role":"user","content":[{"type":"text","text":PLACEHOLDER}]}));
    }
    result
}

/// Rewrites external tool IDs to Claude's accepted alphabet using stable SHA-256 aliases.
pub fn sanitize_tool_id(id: &str) -> String {
    if id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return id.to_owned();
    }
    let digest = Sha256::digest(id.as_bytes());
    let mut result = String::from("toolu_");
    for byte in digest.iter().take(12) {
        result.push_str(&format!("{byte:02x}"));
    }
    result
}

fn sanitize_tool_ids(messages: &mut [Value]) {
    let mut replacements = Vec::new();
    for message in messages.iter() {
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            let id = match block.get("type").and_then(Value::as_str) {
                Some("tool_use" | "server_tool_use") => block.get("id").and_then(Value::as_str),
                Some("tool_result" | "web_search_tool_result") => {
                    block.get("tool_use_id").and_then(Value::as_str)
                }
                _ => None,
            };
            let Some(id) = id else { continue };
            if !valid_tool_id(id) && !replacements.iter().any(|(old, _)| old == id) {
                replacements.push((id.to_owned(), sanitize_tool_id(id)));
            }
        }
    }
    for message in messages {
        let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for block in blocks {
            for (old, new) in &replacements {
                if matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("tool_use" | "server_tool_use")
                ) && block.get("id").and_then(Value::as_str) == Some(old.as_str())
                {
                    block["id"] = json!(new);
                }
                if matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("tool_result" | "web_search_tool_result")
                ) && block.get("tool_use_id").and_then(Value::as_str) == Some(old.as_str())
                {
                    block["tool_use_id"] = json!(new);
                }
            }
        }
    }
}

fn valid_tool_id(id: &str) -> bool {
    id.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_server_tool_id(id: &str) -> bool {
    id.strip_prefix("srvtoolu_").is_some_and(|tail| {
        !tail.is_empty()
            && tail
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strips_foreign_fields_and_repairs_assistant_tail() {
        let source = json!({"messages":[{"role":"user","content":[{"type":"text","text":"  "}]},{"role":"assistant","reasoning_content":"private","content":[{"type":"text","text":"answer  "}]}]});
        let result = sanitize_request(&source, false);
        assert_eq!(result["messages"].as_array().map(Vec::len), Some(3));
        assert_eq!(result["messages"][1]["content"][0]["text"], "answer");
        assert_eq!(result["messages"][2]["content"][0]["text"], PLACEHOLDER);
        assert!(result["messages"][1].get("reasoning_content").is_none());
    }
    #[test]
    fn removes_paired_invalid_server_tools_but_keeps_unknown_blocks() {
        let body = json!({"messages":[{"role":"user","content":[{"type":"server_tool_use","id":"call.bad"},{"type":"tool_result","tool_use_id":"call.bad","content":"bad"},{"type":"container_upload","file_id":"f1"}]}]});
        let result = sanitize_request(&body, false);
        assert_eq!(
            result["messages"][0]["content"],
            json!([{"type":"container_upload","file_id":"f1"}])
        );
    }
    #[test]
    fn retains_intentional_prefill_and_user_tail() {
        let assistant = json!({"messages":[{"role":"assistant","content":"draft  "}]});
        let sanitized = sanitize_request(&assistant, true);
        assert_eq!(sanitized["messages"][0]["role"], "assistant");
        assert_eq!(sanitized["messages"][0]["content"], "draft");
        assert!(crate::claude::trailing::intentional_prefill(&assistant));
        let user = json!({"messages":[{"role":"user","content":"hello"}]});
        assert_eq!(
            crate::claude::trailing::ensure_trailing_user_turn(&user, false),
            user
        );
    }
    #[test]
    fn aliases_invalid_tool_ids_deterministically() {
        let alias = sanitize_tool_id("call/abc.def");
        assert_eq!(alias, sanitize_tool_id("call/abc.def"));
        assert!(
            alias
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        );
    }
}
