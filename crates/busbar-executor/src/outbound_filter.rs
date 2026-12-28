//! Go `fallback_forward.go`: the OpenAI-format filter a Chat-wire body passes last before dispatch.

use busbar_core::{Error, Result};
use busbar_translator::shared::openai_filter::{FilterOptions, filter_openai_format};
use serde_json::Value;

/// Go `providers.StrictReasoningRemoving`: these providers answer 400 or 422 to the reasoning
/// fields a reasoning client replays on assistant history.
fn strict_reasoning_removing(provider: &str) -> bool {
    matches!(provider, "groq" | "mistral" | "cerebras")
        || provider.starts_with("openai-compatible-chat-amd")
}

/// Normalises a Chat Completions body for `provider`; a request that loses every message is
/// answered here with the 400 the upstream would give, instead of spending the call.
pub fn filter_chat_body(provider: &str, model: &str, body: &mut Value) -> Result<()> {
    let options = FilterOptions {
        preserve_cache_control: busbar_translator::claude::preserves_claude_cache_control(
            provider, model,
        ),
        strict_reasoning_removing: strict_reasoning_removing(provider),
        flatten_content: provider == "cloudflare-ai",
    };
    filter_openai_format(body, options)
        .map(drop)
        .map_err(|_| Error::Upstream {
            status: 400,
            body: r#"{"error":{"type":"invalid_request_error","message":"the request carries no messages"}}"#
                .into(),
        })?;
    // Go `normalizeChatTokenFields`: a body naming both token budgets keeps the explicit
    // `max_completion_tokens`; an upstream that rejects the pair would answer 400 otherwise.
    if let Some(object) = body.as_object_mut()
        && object.contains_key("max_completion_tokens")
    {
        object.remove("max_tokens");
    }
    // Cloudflare's endpoint rejects tool rounds for models it does not declare tool-capable, and the
    // default capability is tools:true for unknown models: only the static registry decides.
    if provider == "cloudflare-ai" && !busbar_providers::caps::explicit_tool_support(provider, model) {
        strip_tools_for_non_tool_model(body);
    }
    Ok(())
}

/// Go `flattenToolHistory`: tool turns become prose so a model that cannot emit tool_calls keeps
/// the retrieved context.
pub fn flatten_tool_history(messages: Vec<Value>) -> Vec<Value> {
    messages
        .into_iter()
        .map(|message| {
            let role = message.get("role").and_then(Value::as_str).unwrap_or_default();
            let content = message.get("content").and_then(Value::as_str).unwrap_or_default();
            if role == "tool" {
                return serde_json::json!({"role": "user", "content": format!("[Tool result]\n{content}")});
            }
            let calls = message
                .get("tool_calls")
                .and_then(Value::as_array)
                .filter(|calls| !calls.is_empty());
            if role == "assistant"
                && let Some(calls) = calls
            {
                let mut text = String::new();
                if !content.is_empty() {
                    text.push_str(content);
                    text.push('\n');
                }
                for call in calls {
                    let field = |pointer: &str| {
                        call.pointer(pointer).and_then(Value::as_str).unwrap_or_default()
                    };
                    text.push_str(&format!(
                        "[Call tool {}({})]",
                        field("/function/name"),
                        field("/function/arguments")
                    ));
                }
                return serde_json::json!({"role": "assistant", "content": text.trim()});
            }
            message
        })
        .collect()
}

/// Go `stripToolsForNonToolModel`: drops tool definitions and turns tool history into prose.
pub fn strip_tools_for_non_tool_model(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    for key in ["tools", "tool_choice", "functions"] {
        object.remove(key);
    }
    if let Some(Value::Array(messages)) = object.get_mut("messages")
        && !messages.is_empty()
    {
        *messages = flatten_tool_history(std::mem::take(messages));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // go: internal/handlers/chat/strip_tools_test.go::TestStripToolsForNonToolModel
    #[test]
    fn strips_tool_schemas_and_flattens_tool_turns_for_non_tool_models() {
        let mut body = json!({
            "model":"@cf/meta/llama-3.1-8b-instruct-fp8-fast",
            "tools":[{"type":"function","function":{"name":"recall"}}],
            "tool_choice":"auto",
            "messages":[
                {"role":"system","content":"s"},
                {"role":"user","content":"q"},
                {"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"recall","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"c1","content":"result"}
            ]
        });
        strip_tools_for_non_tool_model(&mut body);
        for key in ["tools", "tool_choice", "functions"] {
            assert!(body.get(key).is_none(), "{key} survived: {body}");
        }
        let messages = body["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 4);
        assert!(messages[2].get("tool_calls").is_none());
        assert!(messages[2]["content"].as_str().unwrap().contains("recall"));
        assert_eq!(messages[3]["role"], "user");
        assert!(messages[3]["content"].as_str().unwrap().contains("result"));
    }

    // go: internal/handlers/chat/strip_tools_test.go::TestStripToolsForNonToolModel_InvalidBodyUnchanged
    #[test]
    fn strip_tools_leaves_non_object_body_unchanged() {
        let mut body = json!("not json");
        let original = body.clone();
        strip_tools_for_non_tool_model(&mut body);
        assert_eq!(body, original);
    }

    // go: internal/handlers/chat/strip_tools_test.go::TestStripToolsForNonToolModel_NoToolsNoChange
    #[test]
    fn strip_tools_leaves_message_shape_unchanged_without_tools() {
        let mut body = json!({"model":"m","messages":[{"role":"user","content":"hi"}]});
        let original = body.clone();
        strip_tools_for_non_tool_model(&mut body);
        assert_eq!(body, original);
    }

    #[test]
    fn strict_providers_lose_replayed_reasoning_and_others_keep_it() {
        let body = || {
            json!({"messages":[
                {"role":"user","content":"hi"},
                {"role":"assistant","content":"yo","reasoning_content":"thought"},
                {"role":"user","content":"again"}
            ]})
        };
        for (provider, kept) in [("groq", false), ("openai-compatible-chat-amd-x", false), ("openai", true)] {
            let mut body = body();
            filter_chat_body(provider, "m", &mut body).unwrap();
            assert_eq!(body["messages"][1].get("reasoning_content").is_some(), kept, "{provider}");
        }
    }

    #[test]
    fn a_body_with_no_messages_left_is_a_400() {
        let mut body = json!({"messages":[]});
        let Err(Error::Upstream { status, body }) = filter_chat_body("openai", "m", &mut body)
        else {
            panic!("an empty conversation must be refused");
        };
        assert_eq!(status, 400);
        assert!(body.contains("the request carries no messages"));
    }
}
