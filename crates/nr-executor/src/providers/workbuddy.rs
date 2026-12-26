use crate::{ExecBody, ExecRequest, ExecResponse, Executor, OpenAiExecutor};
use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use nr_core::{Error, Result, sse::SseParser};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub struct WorkBuddyExecutor;
#[async_trait]
impl Executor for WorkBuddyExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let body = repair(&req.body);
        req.body = body.clone();
        let downstream_stream = req.stream;
        req.stream = true;
        req.body["stream"] = json!(true);
        let mut headers = attribution_headers(&body);
        headers.extend(req.upstream.headers.clone());
        req.upstream.headers = headers;
        let mut response = OpenAiExecutor.execute(req).await?;
        if !downstream_stream && let ExecBody::Stream(mut stream) = response.body {
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                bytes.extend_from_slice(&chunk?);
            }
            let (completion, usage) = aggregate(&bytes)?;
            response.body = ExecBody::Buffered(Bytes::from(serde_json::to_vec(&completion)?));
            if let Some(usage) = usage {
                response.metrics.set_usage(usage);
            }
            return Ok(response);
        }
        if let ExecBody::Buffered(bytes) = response.body {
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|e| Error::Transport(format!("invalid WorkBuddy response: {e}")))?;
            let usage = value
                .get("usage")
                .map(nr_translator::claude::parse_openai_usage);
            if let Some(usage) = usage {
                response.metrics.set_usage(usage);
            }
            response.body = ExecBody::Buffered(Bytes::from(serde_json::to_vec(&value)?));
        }
        Ok(response)
    }
}
fn aggregate(raw: &[u8]) -> Result<(Value, Option<nr_core::Usage>)> {
    let mut parser = SseParser::new();
    let mut events = parser.push(raw);
    events.extend(parser.finish());
    let mut content = String::new();
    let mut usage = None;
    let mut id = String::new();
    let mut model = String::new();
    let mut created = 0;
    let mut finish = String::from("stop");
    for event in events {
        if event.is_done() {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(&event.data) else {
            continue;
        };
        if id.is_empty() {
            id = chunk
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
        }
        if model.is_empty() {
            model = chunk
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
        }
        if created == 0 {
            created = chunk
                .get("created")
                .and_then(Value::as_i64)
                .unwrap_or_default();
        }
        if let Some(value) = chunk.get("usage") {
            usage = Some(nr_translator::claude::parse_openai_usage(value));
        }
        if let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        {
            if let Some(text) = choice.pointer("/delta/content").and_then(Value::as_str) {
                content.push_str(text);
            }
            if let Some(reason) = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                finish = reason.to_owned();
            }
        }
    }
    let mut result = json!({"id":id,"object":"chat.completion","created":created,"model":model,"choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":finish}]});
    if let Some(value) = &usage {
        result["usage"] = json!({"prompt_tokens":value.prompt_tokens,"completion_tokens":value.completion_tokens,"total_tokens":value.total()});
    }
    Ok((result, usage))
}

fn fit_schema(value: &mut Value, depth: usize) {
    if depth > 64 {
        return;
    }
    let Some(schema) = value.as_object_mut() else {
        return;
    };
    if let Some(Value::Array(items)) = schema.remove("items") {
        let schemas = items
            .into_iter()
            .filter(Value::is_object)
            .collect::<Vec<_>>();
        schema.insert(
            "items".into(),
            match schemas.len() {
                0 => json!({}),
                1 => schemas.into_iter().next().unwrap_or_else(|| json!({})),
                _ => json!({"anyOf":schemas}),
            },
        );
        schema.remove("additionalItems");
    }
    if let Some(Value::String(pattern)) = schema.get_mut("pattern") {
        *pattern = pattern.replace("\\0", "\\u0000");
    }
    for key in [
        "items",
        "additionalItems",
        "unevaluatedItems",
        "contains",
        "not",
        "if",
        "then",
        "else",
        "propertyNames",
    ] {
        if let Some(child) = schema.get_mut(key) {
            fit_schema(child, depth + 1);
        }
    }
    for key in ["anyOf", "oneOf", "allOf", "prefixItems"] {
        if let Some(children) = schema.get_mut(key).and_then(Value::as_array_mut) {
            for child in children {
                fit_schema(child, depth + 1);
            }
        }
    }
    for key in [
        "properties",
        "patternProperties",
        "$defs",
        "definitions",
        "dependentSchemas",
    ] {
        if let Some(children) = schema.get_mut(key).and_then(Value::as_object_mut) {
            for child in children.values_mut() {
                fit_schema(child, depth + 1);
            }
        }
    }
    if let Some(required) = schema.get_mut("required") {
        if let Some(items) = required.as_array_mut() {
            items.retain(Value::is_string);
        } else {
            schema.remove("required");
        }
    }
    if let Some(types) = schema.get_mut("type")
        && let Some(items) = types.as_array_mut()
    {
        items.retain(|item| {
            item.as_str().is_some_and(|name| {
                [
                    "string", "number", "integer", "boolean", "object", "array", "null",
                ]
                .contains(&name)
            })
        });
        if items.len() == 1 {
            *types = items[0].clone();
        }
    }
    if let Some(enumeration) = schema.get("enum").and_then(Value::as_array) {
        if enumeration.is_empty() {
            schema.remove("enum");
        } else {
            let kinds = enumeration
                .iter()
                .map(|item| {
                    if item.is_null() {
                        "null"
                    } else if item.is_boolean() {
                        "boolean"
                    } else if item.is_number() {
                        "number"
                    } else if item.is_string() {
                        "string"
                    } else if item.is_array() {
                        "array"
                    } else {
                        "object"
                    }
                })
                .collect::<std::collections::BTreeSet<_>>();
            if kinds.len() == 1 {
                if schema.get("type").is_none() {
                    schema.insert("type".into(), json!(kinds.first()));
                }
            } else {
                let values = schema.remove("enum").unwrap_or(Value::Null);
                let branches=kinds.into_iter().map(|kind|json!({"type":kind,"enum":values.as_array().into_iter().flatten().filter(|item| match kind {"null"=>item.is_null(),"boolean"=>item.is_boolean(),"number"=>item.is_number(),"string"=>item.is_string(),"array"=>item.is_array(),_=>item.is_object()}).cloned().collect::<Vec<_>>()})).collect::<Vec<_>>();
                schema.insert("anyOf".into(), json!(branches));
            }
        }
    }
}

fn repair(body: &Value) -> Value {
    let mut body = body.clone();
    let Some(object) = body.as_object_mut() else {
        return body;
    };
    if let Some(max) = object.remove("max_completion_tokens") {
        object.entry("max_tokens").or_insert(max);
    }
    if object.get("tool_choice").is_some_and(|choice| {
        choice
            .as_str()
            .is_some_and(|word| word.eq_ignore_ascii_case("none"))
    }) {
        object.remove("tool_choice");
        object.remove("tools");
        object.remove("functions");
    } else if let Some(fields) = object.get("tool_choice").and_then(Value::as_object) {
        let choice_type = fields.get("type").and_then(Value::as_str).unwrap_or("");
        let replacement = match choice_type.to_ascii_lowercase().as_str() {
            "none" => {
                object.remove("tools");
                object.remove("functions");
                None
            }
            "auto" | "required" => Some(json!(choice_type)),
            "function" => Some(json!(
                fields
                    .get("function")
                    .and_then(|v| v.get("name"))
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or("auto")
                    .trim()
            )),
            _ => None,
        };
        if let Some(replacement) = replacement {
            object.insert("tool_choice".into(), replacement);
        } else {
            object.remove("tool_choice");
        }
    } else if object.contains_key("tool_choice")
        && !object
            .get("tool_choice")
            .is_some_and(|choice| choice.is_string())
    {
        object.remove("tool_choice");
    }
    if let Some(tools) = object.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            let Some(tool_object) = tool.as_object_mut() else {
                continue;
            };
            if tool_object.get("type").and_then(Value::as_str) == Some("function")
                && !tool_object.contains_key("function")
            {
                if let Some(parameters) = tool_object.get_mut("parameters") {
                    fit_schema(parameters, 0);
                } else {
                    tool_object.insert(
                        "parameters".into(),
                        json!({"type":"object","properties":{}}),
                    );
                }
                continue;
            }
            let function = tool_object.entry("function").or_insert_with(|| json!({}));
            let Some(function) = function.as_object_mut() else {
                continue;
            };
            if let Some(parameters) = function.get_mut("parameters") {
                fit_schema(parameters, 0);
            } else {
                function["parameters"] = json!({"type":"object","properties":{}});
            }
        }
    }
    if let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) {
        let billing = regex::Regex::new(r"(?i)x-anthropic-billing-header:[^\n]*\n?")
            .expect("static billing regex");
        for message in messages.iter_mut() {
            if message.get("role").and_then(Value::as_str) == Some("developer") {
                message["role"] = json!("system");
            }
            if let Some(content) = message
                .get_mut("content")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
                && content.to_ascii_lowercase().contains("x-anthropic-billing-header:")
            {
                message["content"] = json!(billing.replace_all(&content, "").trim());
            }
        }
        if !messages
            .first()
            .is_some_and(|message| message.get("role").and_then(Value::as_str) == Some("system"))
        {
            messages.insert(
                0,
                json!({"role":"system","content":"You are a helpful assistant."}),
            );
        }
        *messages = super::workbuddy_history::align_turn_order(std::mem::take(messages));
    }
    if object
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| {
            !messages
                .first()
                .is_some_and(|m| m.get("role").and_then(Value::as_str) == Some("system"))
        })
        && let Some(m) = object.get_mut("messages").and_then(Value::as_array_mut)
    {
        m.insert(
            0,
            json!({"role":"system","content":"You are a helpful assistant."}),
        )
    }
    super::workbuddy_history::repair_history(body)
}
fn attribution_headers(body: &Value) -> Vec<(String, String)> {
    let session = body
        .get("session_id")
        .or_else(|| body.get("prompt_cache_key"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let first = messages
        .iter()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(|m| m.get("content"))
        .map(signature)
        .unwrap_or_default();
    let conversation = if !session.is_empty() {
        format!("session:{session}")
    } else if !first.is_empty() {
        format!("first:{first}")
    } else {
        String::new()
    };
    let turn = messages
        .iter()
        .enumerate()
        .rev()
        .find(|(i, m)| {
            m.get("role").and_then(Value::as_str) == Some("user")
                && !messages.get(i.saturating_sub(1)).is_some_and(|p| {
                    p.get("role").and_then(Value::as_str) == Some("tool")
                        || (p.get("role").and_then(Value::as_str) == Some("assistant")
                            && p.get("tool_calls")
                                .and_then(Value::as_array)
                                .is_some_and(|v| !v.is_empty()))
                })
        })
        .map(|(index, m)| {
            format!(
                "u{index}:{}",
                m.get("content").map(signature).unwrap_or_default()
            )
        })
        .unwrap_or_default();
    let message = uuid::Uuid::new_v4().simple().to_string();
    let request = if turn.is_empty() {
        message.clone()
    } else {
        id_for("turn", &format!("{conversation}|{turn}"))
    };
    let mut headers = vec![
        ("x-conversation-message-id".into(), message.clone()),
        ("x-request-id".into(), message),
        ("x-conversation-request-id".into(), request),
    ];
    if !conversation.is_empty() {
        headers.push((
            "x-conversation-id".into(),
            id_for("conversation", &conversation),
        ));
    }
    headers
}
fn id_for(kind: &str, key: &str) -> String {
    let digest = Sha256::digest(format!("WorkBuddy/5.5.6|{kind}|{key}").as_bytes());
    hex::encode(digest)[..32].to_owned()
}
fn signature(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| {
                let kind = p.get("type").and_then(Value::as_str).unwrap_or("text");
                if matches!(kind, "tool_result" | "tool-result") {
                    None
                } else if kind == "text" || kind.is_empty() {
                    p.get("text").and_then(Value::as_str).map(str::to_owned)
                } else {
                    let bytes = serde_json::to_vec(p).unwrap_or_default();
                    Some(format!(
                        "[{kind}:{}]",
                        &hex::encode(Sha256::digest(bytes))[..8]
                    ))
                }
            })
            .collect(),
        _ => String::new(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repairs_workbuddy_body_and_builds_stable_attribution() {
        let body = repair(
            &json!({"max_completion_tokens":20,"messages":[{"role":"developer","content":"Codex CLI"},{"role":"user","content":"hi"}]}),
        );
        assert_eq!(body["max_tokens"], 20);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["role"], "user");
        assert!(body.to_string().contains("the assistant"));
        let a = attribution_headers(&body);
        let b = attribution_headers(&body);
        assert_eq!(
            a.iter()
                .find(|(k, _)| k == "x-conversation-request-id")
                .map(|v| &v.1),
            b.iter()
                .find(|(k, _)| k == "x-conversation-request-id")
                .map(|v| &v.1)
        );
    }
}
