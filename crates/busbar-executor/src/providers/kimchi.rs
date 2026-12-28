use async_trait::async_trait;
use busbar_core::Result;
use serde_json::{Map, Value};

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct KimchiExecutor;

#[async_trait]
impl Executor for KimchiExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        clean_body(&mut req.body);
        OpenAiExecutor.execute(req).await
    }
}

fn clean_body(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    merge_system(object);
    for key in [
        "anthropic_version",
        "anthropic_beta",
        "client_metadata",
        "mcp_servers",
        "stop_sequences",
        "thinking",
        "top_k",
        "system",
    ] {
        object.remove(key);
    }
    if let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            let Some(message) = message.as_object_mut() else {
                continue;
            };
            message.remove("cache_control");
            if message
                .get("role")
                .and_then(Value::as_str)
                .is_some_and(|role| role == "assistant")
                && message
                    .get("reasoning_content")
                    .and_then(Value::as_str)
                    .is_some_and(|reasoning| reasoning.len() > 8)
            {
                message.remove("reasoning_content");
            }
            if let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) {
                for part in parts {
                    if let Some(part) = part.as_object_mut() {
                        part.remove("cache_control");
                        part.remove("signature");
                    }
                }
            }
        }
    }
    if let Some(tools) = object.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            if let Some(tool) = tool.as_object_mut() {
                tool.remove("cache_control");
            }
        }
    }
}

fn merge_system(object: &mut Map<String, Value>) {
    let Some(system) = object.get("system") else {
        return;
    };
    let system_text = system_text(system);
    if system_text.is_empty() {
        return;
    }
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    if let Some(existing) = messages
        .iter_mut()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
    {
        let Some(existing) = existing.as_object_mut() else {
            return;
        };
        match existing.get_mut("content") {
            Some(Value::String(content)) => {
                *content = format!("{system_text}\n\n{content}");
            }
            Some(Value::Array(content)) => {
                content.insert(0, serde_json::json!({"type":"text","text":system_text}))
            }
            _ => {}
        }
        return;
    }
    messages.insert(
        0,
        serde_json::json!({"role":"system","content":system_text}),
    );
}

fn system_text(system: &Value) -> String {
    match system {
        Value::String(text) => text.trim().to_owned(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.as_str()),
                Value::Object(part) => part.get("text").and_then(Value::as_str),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cleaned(mut body: Value) -> Value {
        clean_body(&mut body);
        body
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestCleanKimchiBody_TopLevelDrops
    #[test]
    fn kimchi_drops_unsupported_top_level_fields() {
        let body = cleaned(json!({"model":"m","anthropic_version":"v","anthropic_beta":[],"client_metadata":{},"stop_sequences":[],"thinking":{},"top_k":20}));
        for field in ["anthropic_version","anthropic_beta","client_metadata","stop_sequences","thinking","top_k"] {
            assert!(body.get(field).is_none(), "{field}: {body}");
        }
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestCleanKimchiBody_SystemMerge
    #[test]
    fn kimchi_merges_top_level_system_before_existing_system_message() {
        let body = cleaned(json!({"system":"You are helpful","messages":[{"role":"system","content":"Existing"},{"role":"user","content":"hi"}]}));
        assert_eq!(body["messages"][0]["content"], "You are helpful\n\nExisting");
        assert!(body.get("system").is_none());
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestCleanKimchiBody_SystemArray
    #[test]
    fn kimchi_converts_system_blocks_to_text() {
        let body = cleaned(json!({"system":[{"type":"text","text":"part1"},{"type":"text","text":"part2"}],"messages":[{"role":"user","content":"hi"}]}));
        assert_eq!(body["messages"][0]["role"], "system");
        assert!(body["messages"][0]["content"].as_str().unwrap_or_default().contains("part1\npart2"));
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestCleanKimchiBody_ExistingSystemMessage
    #[test]
    fn kimchi_top_level_system_overrides_by_prepend() {
        let body = cleaned(json!({"system":"override","messages":[{"role":"system","content":"existing"},{"role":"user","content":"hi"}]}));
        assert_eq!(body["messages"][0]["content"], "override\n\nexisting");
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestCleanKimchiBody_StripMessageArtifacts
    #[test]
    fn kimchi_strips_message_cache_and_signature_artifacts() {
        let body = cleaned(json!({"messages":[{"role":"user","content":[{"type":"text","text":"hi","cache_control":{},"signature":"s"}],"cache_control":{}}]}));
        assert!(body["messages"][0].get("cache_control").is_none());
        assert!(body["messages"][0]["content"][0].get("cache_control").is_none());
        assert!(body["messages"][0]["content"][0].get("signature").is_none());
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestCleanKimchiBody_StripToolArtifacts
    #[test]
    fn kimchi_strips_tool_cache_control() {
        let body = cleaned(json!({"tools":[{"name":"search","cache_control":{}}]}));
        assert!(body["tools"][0].get("cache_control").is_none());
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestCleanKimchiBody_ReasoningContentLong
    #[test]
    fn kimchi_drops_long_assistant_reasoning() {
        let body = cleaned(json!({"messages":[{"role":"assistant","content":"final","reasoning_content":"long private reasoning trace"}]}));
        assert!(body["messages"][0].get("reasoning_content").is_none());
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestCleanKimchiBody_ReasoningContentShort
    #[test]
    fn kimchi_keeps_short_reasoning_placeholder() {
        let body = cleaned(json!({"messages":[{"role":"assistant","content":"final","reasoning_content":" "}]}));
        assert_eq!(body["messages"][0]["reasoning_content"], " ");
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestKimchiSystemToText_String
    #[test]
    fn kimchi_system_string_is_preserved_as_text() {
        let body = cleaned(json!({"system":"be helpful","messages":[{"role":"user","content":"hi"}]}));
        assert_eq!(body["messages"][0]["content"], "be helpful");
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestKimchiSystemToText_Array
    #[test]
    fn kimchi_system_text_blocks_are_joined_in_order() {
        let body = cleaned(json!({"system":[{"type":"text","text":"part1"},{"type":"text","text":"part2"}],"messages":[{"role":"user","content":"hi"}]}));
        assert_eq!(body["messages"][0]["content"], "part1\npart2");
    }

    // go: internal/handlers/chat/kimchi_handler_test.go::TestKimchiSystemToText_Nil
    #[test]
    fn kimchi_null_system_adds_no_message() {
        let body = cleaned(json!({"system":null,"messages":[{"role":"user","content":"hi"}]}));
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(1));
        assert!(body.get("system").is_none());
    }

    #[test]
    fn strips_vendor_fields_and_merges_system_prompt() {
        let mut body = json!({
            "system":"Rules",
            "anthropic_version":"ignored",
            "stop_sequences":["END"],
            "messages":[
                {"role":"system","content":"Existing","cache_control":{"type":"ephemeral"}},
                {"role":"assistant","content":"answer","reasoning_content":"a private reasoning trace"}
            ],
            "tools":[{"name":"lookup","cache_control":{"type":"ephemeral"}}]
        });
        clean_body(&mut body);
        assert_eq!(body["messages"][0]["content"], "Rules\n\nExisting");
        assert!(body.get("system").is_none());
        assert!(body.get("anthropic_version").is_none());
        assert!(body.get("stop_sequences").is_none());
        assert!(body["messages"][0].get("cache_control").is_none());
        assert!(body["messages"][1].get("reasoning_content").is_none());
        assert!(body["tools"][0].get("cache_control").is_none());
    }
}
