//! Go `buildResponsesBody` (`transform_responses.go`): a Chat Completions body (or one that already
//! speaks the Responses dialect) becomes the body a Responses upstream accepts.

use serde_json::{Map, Value, json};

/// A Responses call id is at most this many bytes; longer ones are cut.
const MAX_CALL_ID_LEN: usize = 64;

pub(crate) fn build(body: &Value) -> Value {
    match body.as_object() {
        Some(object) if object.get("input").is_some_and(|input| !input.is_null()) => {
            Value::Object(responses_dialect(object.clone()))
        }
        _ => chat_dialect(body),
    }
}

/// Go `cleanResponsesModel`: drops the opencode prefix and the `(level)` thinking override.
fn clean_model(model: &str) -> String {
    let clean = model.strip_prefix("oc/").unwrap_or(model);
    let clean = clean.strip_prefix("opencode/").unwrap_or(clean);
    clean.split('(').next().unwrap_or(clean).to_owned()
}

fn clamp_call_id(id: &str) -> String {
    if id.len() <= MAX_CALL_ID_LEN {
        return id.to_owned();
    }
    let mut cut = MAX_CALL_ID_LEN;
    while !id.is_char_boundary(cut) {
        cut -= 1;
    }
    id[..cut].to_owned()
}

fn placeholder_message() -> Value {
    json!({"type":"message","role":"user","content":[{"type":"input_text","text":"..."}]})
}

/// Raises a positive output limit below the Responses minimum of 16.
fn clamp_output_limit(object: &mut Map<String, Value>) {
    let low = object
        .get("max_output_tokens")
        .and_then(|limit| limit.as_i64().or_else(|| limit.as_f64().map(|n| n as i64)))
        .is_some_and(|limit| limit > 0 && limit < 16);
    if low {
        object.insert("max_output_tokens".into(), json!(16));
    }
}

fn present(object: &Map<String, Value>, key: &str) -> Option<Value> {
    object.get(key).filter(|value| !value.is_null()).cloned()
}

/// The body already carries `input`: normalise the fields every Responses upstream needs.
fn responses_dialect(mut m: Map<String, Value>) -> Map<String, Value> {
    let model = clean_model(m.get("model").and_then(Value::as_str).unwrap_or_default());
    m.insert("model".into(), json!(model));
    m.insert("stream".into(), json!(true));
    m.insert("store".into(), json!(false));
    if m.get("max_output_tokens").is_none_or(Value::is_null)
        && let Some(limit) = present(&m, "max_completion_tokens").or_else(|| present(&m, "max_tokens"))
    {
        m.insert("max_output_tokens".into(), limit);
    }
    clamp_output_limit(&mut m);
    m.remove("max_tokens");
    m.remove("max_completion_tokens");

    match m.get("input") {
        Some(Value::String(text)) => {
            let text = text.trim();
            let text = if text.is_empty() { "..." } else { text };
            m.insert(
                "input".into(),
                json!([{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}]),
            );
        }
        Some(Value::Array(items)) if items.is_empty() => {
            m.insert("input".into(), json!([placeholder_message()]));
        }
        _ => {}
    }

    repair_call_ids(&mut m);

    if let Some(tools) = m.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            if let Some(parameters) = tool.get_mut("parameters").filter(|parameters| parameters.is_object()) {
                strip_unsupported_patterns(parameters);
            }
        }
    }
    m
}

/// PR #4090: restores a `call_id` a replayed history lost and clamps overlong ones.
fn repair_call_ids(m: &mut Map<String, Value>) {
    let Some(items) = m.get_mut("input").and_then(Value::as_array_mut) else {
        return;
    };
    let mut pending: Vec<String> = Vec::new();
    let mut seq = 0;
    for item in items {
        let Some(object) = item.as_object_mut() else {
            continue;
        };
        let kind = object.get("type").and_then(Value::as_str).unwrap_or_default().to_owned();
        let call_id = object.get("call_id").and_then(Value::as_str).unwrap_or_default().to_owned();
        match kind.as_str() {
            "function_call" | "custom_tool_call" => {
                let mut id = call_id;
                if id.is_empty() {
                    id = format!("call_{seq}");
                    seq += 1;
                    object.insert("call_id".into(), json!(id));
                }
                if id.len() > MAX_CALL_ID_LEN {
                    id = clamp_call_id(&id);
                    object.insert("call_id".into(), json!(id));
                }
                pending.push(id);
            }
            "function_call_output" | "custom_tool_call_output" => {
                // Codex also accepts a function result addressed by name, with no preceding call;
                // an invented id would make it require a call that does not exist.
                let named = object
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| !name.trim().is_empty());
                if kind == "function_call_output" && call_id.is_empty() && named {
                    continue;
                }
                let mut id = call_id;
                if !id.is_empty() {
                    if let Some(at) = pending.iter().position(|pending| *pending == id) {
                        pending.remove(at);
                    }
                } else if !pending.is_empty() {
                    id = pending.remove(0);
                    object.insert("call_id".into(), json!(id));
                } else {
                    id = format!("call_{seq}");
                    seq += 1;
                    object.insert("call_id".into(), json!(id));
                }
                if id.len() > MAX_CALL_ID_LEN {
                    object.insert("call_id".into(), json!(clamp_call_id(&id)));
                }
            }
            _ => {}
        }
    }
}

/// Go `ExtractSimpleText`: a string, or the first non-empty text block.
fn simple_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .find(|text| !text.is_empty())
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    }
}

/// Go `convertUserContent`.
fn user_message(content: &Value) -> Value {
    let parts = match content {
        Value::String(text) if !text.is_empty() => vec![json!({"type":"input_text","text":text})],
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                if let Some(text) = block.get("text").and_then(Value::as_str).filter(|text| !text.is_empty()) {
                    parts.push(json!({"type":"input_text","text":text}));
                }
                if let Some(url) = block.pointer("/image_url/url").and_then(Value::as_str) {
                    parts.push(json!({"type":"input_image","image_url":url}));
                }
            }
            parts
        }
        _ => Vec::new(),
    };
    let content = if parts.is_empty() {
        json!([{"type":"input_text","text":"..."}])
    } else {
        Value::Array(parts)
    };
    json!({"type":"message","role":"user","content":content})
}

fn assistant_message(content: &Value) -> Option<Value> {
    let parts: Vec<Value> = match content {
        Value::String(text) if !text.is_empty() => vec![json!({"type":"output_text","text":text})],
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .filter(|text| !text.is_empty())
            .map(|text| json!({"type":"output_text","text":text}))
            .collect(),
        _ => Vec::new(),
    };
    (!parts.is_empty()).then(|| json!({"type":"message","role":"assistant","content":parts}))
}

/// Removes `isolation` from the JSON arguments of an `Agent` call replayed from history, which
/// breaks the loop where a model mimics earlier worktree probes.
fn strip_agent_isolation(arguments: &str) -> String {
    if !arguments.contains("isolation") {
        return arguments.to_owned();
    }
    match serde_json::from_str::<Value>(arguments) {
        Ok(Value::Object(mut object)) => {
            if object.remove("isolation").is_none() {
                return arguments.to_owned();
            }
            serde_json::to_string(&object).unwrap_or_else(|_| arguments.to_owned())
        }
        _ => arguments.to_owned(),
    }
}

/// Go `responsesTextFormat`: Chat `response_format` onto the Responses `text.format`.
fn text_format(format: &Value) -> Option<Value> {
    match format.get("type").and_then(Value::as_str)? {
        "json_object" => Some(json!({"type":"json_object"})),
        "json_schema" => {
            let spec = format.get("json_schema").filter(|spec| !spec.is_null())?;
            let schema = spec.get("schema").filter(|schema| !schema.is_null())?;
            let name = spec
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or("response");
            // A missing strict flag is strict; only an explicit false turns it off.
            let strict = spec.get("strict").and_then(Value::as_bool).unwrap_or(true);
            Some(json!({"type":"json_schema","name":name,"strict":strict,"schema":schema}))
        }
        _ => None,
    }
}

fn convert_tools(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .filter_map(|tool| {
            let mut name = tool.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
            let mut converted = Map::new();
            converted.insert("type".into(), json!("function"));
            let mut strict = tool.get("strict").and_then(Value::as_bool);
            // A flat-shaped tool carries its own parameters, a Messages tool its `input_schema`.
            if let Some(parameters) = tool
                .get("parameters")
                .or_else(|| tool.get("input_schema"))
                .filter(|parameters| parameters.is_object())
            {
                let mut parameters = parameters.clone();
                strip_unsupported_patterns(&mut parameters);
                converted.insert("parameters".into(), parameters);
            }
            if let Some(function) = tool.get("function").filter(|function| function.is_object()) {
                name = function.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
                if let Some(description) = function
                    .get("description")
                    .and_then(Value::as_str)
                    .filter(|description| !description.is_empty())
                {
                    converted.insert("description".into(), json!(description));
                }
                let mut parameters = match function.get("parameters") {
                    Some(parameters @ Value::Object(_)) => parameters.clone(),
                    _ => json!({}),
                };
                let object = parameters.as_object_mut().expect("parameters is an object");
                if object.get("type").is_none_or(Value::is_null) {
                    object.insert("type".into(), json!("object"));
                }
                if object.get("properties").is_none_or(Value::is_null) {
                    object.insert("properties".into(), json!({}));
                }
                strip_unsupported_patterns(&mut parameters);
                converted.insert("parameters".into(), parameters);
                // Nested strict (Chat Completions) wins over a flat one.
                if let Some(nested) = function.get("strict").and_then(Value::as_bool) {
                    strict = Some(nested);
                }
            }
            if name.is_empty() {
                return None;
            }
            if name == "Agent"
                && let Some(properties) = converted
                    .get_mut("parameters")
                    .and_then(|parameters| parameters.get_mut("properties"))
                    .and_then(Value::as_object_mut)
            {
                properties.remove("isolation");
            }
            converted.insert("name".into(), json!(name));
            // Chat tools are non-strict by default; Responses may otherwise normalise an omitted
            // strict and make every optional parameter mandatory.
            converted.insert("strict".into(), json!(strict.unwrap_or(false)));
            Some(Value::Object(converted))
        })
        .collect()
}

/// Go `StripCodexUnsupportedPatterns`: drops `pattern`s the Codex validator rejects.
fn strip_unsupported_patterns(schema: &mut Value) {
    crate::providers::codex::strip_unsupported_codex_patterns(schema);
}

fn chat_dialect(body: &Value) -> Value {
    let empty = Map::new();
    let object = body.as_object().unwrap_or(&empty);
    let mut instructions = body
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut input: Vec<Value> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut declared: Vec<String> = Vec::new();
    let mut seq = 0;
    let messages = body.get("messages").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    for message in messages {
        let content = message.get("content").unwrap_or(&Value::Null);
        match message.get("role").and_then(Value::as_str).unwrap_or_default() {
            "system" | "developer" => {
                let text = simple_text(content);
                if !text.is_empty() {
                    if instructions.is_empty() {
                        instructions = text;
                    } else {
                        instructions = format!("{instructions}\n\n{text}");
                    }
                }
            }
            "user" => input.push(user_message(content)),
            "assistant" => {
                input.extend(assistant_message(content));
                let calls = message.get("tool_calls").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
                for (index, call) in calls.iter().enumerate() {
                    let name = call.pointer("/function/name").and_then(Value::as_str).unwrap_or_default().trim();
                    // Strict Responses upstreams reject a nameless call (#444).
                    if name.is_empty() {
                        continue;
                    }
                    let id = match call.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
                        Some(id) => id.to_owned(),
                        None => format!("call_{seq}_{index}"),
                    };
                    pending.push(id.clone());
                    declared.push(clamp_call_id(&id));
                    let arguments = call.pointer("/function/arguments").and_then(Value::as_str).unwrap_or_default();
                    let arguments = if name == "Agent" {
                        strip_agent_isolation(arguments)
                    } else {
                        arguments.to_owned()
                    };
                    input.push(json!({"type":"function_call","call_id":clamp_call_id(&id),"name":name,"arguments":arguments}));
                }
                seq += 1;
            }
            "tool" => {
                let text = simple_text(content);
                let id = match message.get("tool_call_id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
                    Some(id) => {
                        if let Some(at) = pending.iter().position(|pending| pending == id) {
                            pending.remove(at);
                        }
                        id.to_owned()
                    }
                    None if !pending.is_empty() => pending.remove(0),
                    // No call to attach it to: sending an invented id is the upstream 502.
                    None => continue,
                };
                // A result whose call fell off the front of a trimmed history is dropped: the
                // Codex backend answers 502 "No tool call found for function call output".
                if !declared.contains(&clamp_call_id(&id)) {
                    continue;
                }
                input.push(json!({"type":"function_call_output","call_id":clamp_call_id(&id),"output":text}));
            }
            _ => {}
        }
    }

    let mut request = Map::new();
    request.insert(
        "model".into(),
        json!(clean_model(body.get("model").and_then(Value::as_str).unwrap_or_default())),
    );
    request.insert("input".into(), Value::Array(input));
    request.insert("stream".into(), json!(true));
    request.insert("store".into(), json!(false));
    if !instructions.is_empty() {
        request.insert("instructions".into(), json!(instructions));
    }
    if let Some(limit) = ["max_output_tokens", "max_completion_tokens", "max_tokens"]
        .into_iter()
        .find_map(|key| present(object, key))
    {
        request.insert("max_output_tokens".into(), limit);
    }
    clamp_output_limit(&mut request);
    for key in ["temperature", "top_p"] {
        if let Some(value) = body.get(key).filter(|value| value.is_number()) {
            request.insert(key.into(), value.clone());
        }
    }

    let effort = body
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .filter(|effort| !effort.is_empty());
    let existing = body.get("reasoning").filter(|reasoning| !reasoning.is_null());
    if let Some(effort) = effort {
        // GPT-5.6 and GPT-6 take `max`; older Responses models stop at `xhigh`.
        let model = request["model"].as_str().unwrap_or_default();
        let takes_max = model.starts_with("gpt-5.6") || model.starts_with("gpt-6");
        let effort = if effort == "max" && !takes_max { "xhigh" } else { effort };
        let mut reasoning = Map::new();
        reasoning.insert("summary".into(), json!("auto"));
        if let Some(Value::Object(existing)) = existing {
            reasoning.extend(existing.clone());
        }
        reasoning.insert("effort".into(), json!(effort));
        request.insert("reasoning".into(), Value::Object(reasoning));
    } else if let Some(existing) = existing {
        request.insert("reasoning".into(), existing.clone());
    }

    if let Some(format) = body.get("response_format").and_then(text_format) {
        request.insert("text".into(), json!({"format":format}));
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        let tools = convert_tools(tools);
        if !tools.is_empty() {
            request.insert("tools".into(), Value::Array(tools));
        }
    }
    // Responses names the forced function directly; every other value passes through unchanged.
    if let Some(choice) = body.get("tool_choice") {
        let choice = match choice.pointer("/function/name") {
            Some(name) => json!({"type": "function", "name": name}),
            None => choice.clone(),
        };
        request.insert("tool_choice".into(), choice);
    }
    // Presence matters more than the value: the destination decides what null, "" or "fast" mean.
    if let Some(tier) = body.get("service_tier") {
        request.insert("service_tier".into(), tier.clone());
    }
    if let Some(key) = present(object, "prompt_cache_key") {
        request.insert("prompt_cache_key".into(), key);
    }
    if let Some(parallel) = body.get("parallel_tool_calls").filter(|value| value.is_boolean()) {
        request.insert("parallel_tool_calls".into(), parallel.clone());
    }
    Value::Object(request)
}
