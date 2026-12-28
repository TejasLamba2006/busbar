use std::collections::{HashMap, HashSet};

use busbar_core::{Error, Result};
use serde_json::{Map, Value, json};

use crate::shared::schema::clean_parameters_schema;

use super::{
    parts::{
        convert_content_to_parts, extract_content_string, normalize_contents_for_model,
        sanitize_function_response_payload, tool_media_parts,
    },
    stores::GeminiStores,
    types::{
        Content, FuncResp, FunctionCall, FunctionDecl, FunctionResponse, GeminiRequest, Part, Tool,
    },
};

/// Provider capability lookup required by Gemini request translation.
pub trait ModelCaps: Send + Sync {
    /// Whether provider/model supports Gemini thinking.
    fn supports_thinking(&self, provider: &str, model: &str) -> bool;
    /// Provider/model thinking wire format, for example `budget` or `level`.
    fn thinking_format(&self, provider: &str, model: &str) -> Option<&str>;
    /// Maximum output tokens for provider/model, or `None` when unknown.
    fn max_output_tokens(&self, provider: &str, model: &str) -> Option<u64>;
    /// Supported thinking levels, empty when model has no enumerated levels.
    fn supported_thinking_levels(&self, provider: &str, model: &str) -> &[String];
}

/// Result of resolving a client's thinking intent to Gemini's wire config.
#[derive(Debug, Clone, PartialEq)]
pub struct ThinkingPlan {
    /// Gemini `generationConfig.thinkingConfig` value.
    pub config: Value,
    /// Minimum output token count required by selected mode.
    pub output_floor: u64,
}

/// Thinking intent mapping supplied by the integration layer.
pub trait ThinkingPlanner: Send + Sync {
    /// Maps request reasoning options to Gemini config using model capabilities.
    fn plan(&self, model: &str, body: &Value, caps: &dyn ModelCaps) -> Option<ThinkingPlan>;
}

/// Non-owning dependencies for request conversion.
pub struct GeminiContext<'a> {
    /// Conversation-scoped thought-signature and tool-name store.
    pub stores: &'a dyn GeminiStores,
    /// Model capability registry; do not implement with a partial local table.
    pub caps: &'a dyn ModelCaps,
    /// Thinking-intent translator.
    pub thinking: &'a dyn ThinkingPlanner,
    /// Conversation ID for signature lookup.
    pub session_id: &'a str,
    /// API key ID used when session ID is empty.
    pub api_key_id: &'a str,
}

/// Request converter signature exposed for integration.
pub type TranslateOpenAIToGemini = fn(&Value, &GeminiContext<'_>) -> Result<Value>;

pub(super) fn translate(body: &Value, ctx: &GeminiContext<'_>) -> Result<Value> {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::bad_request("parse messages: expected array"))?;
    let mut request = GeminiRequest::default();
    let mut system = Vec::new();
    let mut names: HashMap<String, Vec<String>> = HashMap::new();
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                let name = call
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !id.is_empty() && !name.is_empty() {
                    names
                        .entry(id.to_string())
                        .or_default()
                        .push(name.to_string());
                    let clean = clean_id(id);
                    if clean != id {
                        names
                            .entry(clean.to_owned())
                            .or_default()
                            .push(name.to_string());
                    }
                }
            }
        }
    }
    let mut name_cursor = HashMap::<String, usize>::new();
    let mut emitted_ids = HashSet::new();
    let mut response_ids = HashMap::<String, Vec<String>>::new();
    let mut id_cursor = HashMap::<String, usize>::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let content = message.get("content").unwrap_or(&Value::Null);
        match role {
            "system" | "developer" => {
                let text = extract_content_string(content);
                if !text.trim().is_empty() {
                    system.push(Part::text(text));
                }
            }
            "user" => {
                let parts = convert_content_to_parts(content);
                if !parts.is_empty() {
                    request.contents.push(Content {
                        role: "user".into(),
                        parts,
                    });
                }
            }
            "assistant" => {
                let mut parts = convert_content_to_parts(content);
                if parts.iter().all(|p| p.text.is_empty())
                    && message
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_none_or(Vec::is_empty)
                    && let Some(reasoning) = message
                        .get("reasoning_content")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    parts.push(Part::text(reasoning));
                }
                let mut first_call = true;
                if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                        let clean = clean_id(id).to_owned();
                        let name = call
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let args_text = call
                            .pointer("/function/arguments")
                            .and_then(Value::as_str)
                            .unwrap_or("{}");
                        let args_value =
                            serde_json::from_str::<Value>(args_text).unwrap_or(Value::Null);
                        let args = match args_value {
                            Value::Object(args) => args,
                            Value::Null => Map::new(),
                            value => Map::from_iter([("value".into(), value)]),
                        };
                        let mut signature = extract_thought_sig(id);
                        if signature.is_empty() {
                            signature = ctx.stores.thought_signature(
                                id,
                                ctx.session_id,
                                model,
                                ctx.api_key_id,
                            );
                        }
                        if signature.is_empty() && first_call {
                            signature = super::DEFAULT_THINKING_SIGNATURE.into();
                        }
                        first_call = false;
                        let emitted = unique_id(&clean, &mut emitted_ids);
                        response_ids
                            .entry(clean.clone())
                            .or_default()
                            .push(emitted.clone());
                        if id != clean {
                            response_ids
                                .entry(id.to_owned())
                                .or_default()
                                .push(emitted.clone());
                        }
                        parts.push(Part {
                            thought_signature: signature,
                            function_call: Some(FunctionCall {
                                name: name.to_owned(),
                                args,
                                id: emitted,
                            }),
                            ..Part::default()
                        });
                    }
                }
                if !parts.is_empty() {
                    request.contents.push(Content {
                        role: "model".into(),
                        parts,
                    });
                }
            }
            "tool" => {
                let id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let clean = clean_id(id).to_owned();
                let mut name = take_name(&names, &mut name_cursor, id, &clean);
                if name.is_empty() {
                    name = ctx.stores.tool_call_name(id, ctx.session_id);
                }
                if name.is_empty() {
                    name = clean.clone();
                }
                let resp_id = take_response_id(&response_ids, &mut id_cursor, id, &clean)
                    .unwrap_or_else(|| clean.clone());
                let raw = extract_content_string(content);
                let result =
                    serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({"output": raw}));
                let mut result = result;
                sanitize_function_response_payload(&mut result);
                let mut parts = vec![Part {
                    function_response: Some(FunctionResponse {
                        name,
                        id: resp_id,
                        response: Some(FuncResp { result }),
                    }),
                    ..Part::default()
                }];
                parts.extend(tool_media_parts(content));
                request.contents.push(Content {
                    role: "user".into(),
                    parts,
                });
            }
            _ => {}
        }
    }
    if !system.is_empty() {
        request.system_instruction = Some(Content {
            role: "user".into(),
            parts: system,
        });
    }
    request.contents = normalize_contents_for_model(request.contents, model);
    let tool_choice = body
        .get("tool_choice")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mode = match tool_choice {
        "none" => "NONE",
        "required" => "ANY",
        _ => "VALIDATED",
    };
    if tool_choice != "none"
        && let Some(tools) = body.get("tools").and_then(Value::as_array)
    {
        let declarations = tools
            .iter()
            .filter_map(|tool| {
                let function = tool.get("function")?;
                let name = function.get("name")?.as_str()?;
                Some(FunctionDecl {
                    name: name.to_owned(),
                    description: function
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    parameters: function.get("parameters").map(clean_parameters_schema),
                })
            })
            .collect::<Vec<_>>();
        if !declarations.is_empty() {
            request.tools = vec![Tool {
                function_declarations: declarations,
            }];
            request.tool_config = Some(json!({"functionCallingConfig":{"mode":mode}}));
        }
    }
    if tool_choice == "none" {
        request.tool_config = Some(json!({"functionCallingConfig":{"mode":"NONE"}}));
    }
    let mut generation = Map::new();
    let gemini4 = super::parts::is_gemini4_model(model);
    if !gemini4 {
        for (source, target) in [
            ("temperature", "temperature"),
            ("top_p", "topP"),
            ("top_k", "topK"),
        ] {
            if let Some(value) = body.get(source) {
                generation.insert(target.into(), value.clone());
            }
        }
        for (source, target) in [
            ("frequency_penalty", "frequencyPenalty"),
            ("presence_penalty", "presencePenalty"),
        ] {
            // Clients send the zero default on every request and several Gemini models
            // answer 400 to the field itself, so only a real penalty goes on the wire.
            if let Some(value) = body.get(source)
                && value.as_f64().is_some_and(|penalty| penalty != 0.0)
            {
                generation.insert(target.into(), value.clone());
            }
        }
    }
    let stops: Vec<&Value> = match body.get("stop") {
        Some(Value::Array(stops)) => stops.iter().collect(),
        Some(stop) => vec![stop],
        None => Vec::new(),
    };
    // Gemini refuses more than five.
    let stops: Vec<&str> = stops
        .into_iter()
        .filter_map(Value::as_str)
        .filter(|stop| !stop.is_empty())
        .take(5)
        .collect();
    if !stops.is_empty() {
        generation.insert("stopSequences".into(), json!(stops));
    }
    let mut max_tokens = body
        .get("max_tokens")
        .or_else(|| body.get("max_completion_tokens"))
        .and_then(Value::as_u64);
    if ctx.caps.supports_thinking("", model)
        && let Some(_format) = ctx.caps.thinking_format("", model)
    {
        let _levels = ctx.caps.supported_thinking_levels("", model);
    }
    if let Some(plan) = ctx.thinking.plan(model, body, ctx.caps) {
        generation.insert("thinkingConfig".into(), plan.config);
        let cap = ctx.caps.max_output_tokens("", model).unwrap_or(0);
        let floor = if cap > 0 {
            plan.output_floor.min(cap)
        } else {
            plan.output_floor
        };
        if floor > max_tokens.unwrap_or(0) {
            max_tokens = Some(floor);
        }
    }
    if let Some(tokens) = max_tokens {
        generation.insert("maxOutputTokens".into(), json!(tokens));
    }
    if let Some((mime, schema)) =
        super::response_format(body.get("response_format").unwrap_or(&Value::Null))
    {
        generation.insert("responseMimeType".into(), json!(mime));
        if let Some(schema) = schema {
            generation.insert("responseJsonSchema".into(), schema);
        }
    }
    if !generation.is_empty() {
        request.generation_config = Some(Value::Object(generation));
    }
    serde_json::to_value(request).map_err(Error::from)
}

fn clean_id(id: &str) -> &str {
    id.rsplit_once("__ts__").map_or(id, |(clean, _)| clean)
}

fn unique_id(id: &str, used: &mut HashSet<String>) -> String {
    if id.is_empty() || used.insert(id.to_owned()) {
        return id.to_owned();
    }
    for suffix in 2u64.. {
        let candidate = format!("{id}-{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}

/// Name a tool result must carry: the oldest unconsumed call recorded for its id (an id is only
/// unique within one assistant turn). Once the queue is drained, an extra result for a known id
/// keeps that id's latest tool name; empty when no call for the id is known.
fn take_name(
    queues: &HashMap<String, Vec<String>>,
    cursors: &mut HashMap<String, usize>,
    id: &str,
    clean: &str,
) -> String {
    let key = if queues.get(id).is_some_and(|q| !q.is_empty()) || clean == id {
        id
    } else {
        clean
    };
    let queue = queues.get(key).map(Vec::as_slice).unwrap_or_default();
    let cursor = cursors.entry(key.to_owned()).or_default();
    if let Some(name) = queue.get(*cursor) {
        *cursor += 1;
        return name.clone();
    }
    [id, clean]
        .iter()
        .find_map(|k| queues.get(*k).and_then(|q| q.last()))
        .cloned()
        .unwrap_or_default()
}

fn take_response_id(
    queues: &HashMap<String, Vec<String>>,
    cursors: &mut HashMap<String, usize>,
    id: &str,
    clean: &str,
) -> Option<String> {
    for key in [id, clean] {
        let cursor = cursors.entry(key.to_owned()).or_default();
        if let Some(value) = queues.get(key).and_then(|q| q.get(*cursor)) {
            *cursor += 1;
            return Some(value.clone());
        }
    }
    None
}

/// Signature a client echoed back in a `__ts__<sig>` tool-call id suffix (normalized), or empty.
pub fn extract_thought_sig(id: &str) -> String {
    match id.rsplit_once("__ts__") {
        Some((_, sig)) if !sig.is_empty() => {
            crate::shared::signature_store::normalize_gemini_thought_signature(sig)
        }
        _ => String::new(),
    }
}
