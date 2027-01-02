//! OpenAI/Claude body to spec-compliant Claude Messages request (Go `provider_claude_messages.go`,
//! `claude_messages_normalize.go`, `claude_images.go`, `claude_thinking.go`).

use std::{borrow::Cow, collections::HashMap, sync::LazyLock};

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// Marks an intermediate message whose image parts were all unrepresentable.
const IMAGE_EMPTIED_MARKER: &str = "\u{0}imageEmptied";
const MIN_THINKING_BUDGET: i64 = 1024;
const THINKING_OUTPUT_HEADROOM: i64 = 1024;

static BILLING_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^x-anthropic-billing-header:[^\n]*(?:\r?\n)?").expect("billing header regex")
});

/// Go `EnsureClaudeMessagesFor`: `provider` selects the capability row that decides the thinking format.
pub fn ensure_claude_messages_for(body: &[u8], provider: &str, model: &str) -> Vec<u8> {
    let Ok(Value::Object(mut req)) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if !model.is_empty() {
        req.insert("model".into(), json!(model));
    }

    let positive = |key: &str| {
        req.get(key)
            .and_then(Value::as_f64)
            .map_or(0, |value| value as i64)
    };
    let mut max_tokens = positive("max_tokens");
    if max_tokens <= 0 {
        max_tokens = positive("max_completion_tokens");
    }
    let limit_sent = max_tokens > 0;
    if !limit_sent {
        max_tokens = i64::from(busbar_providers::caps::default_claude_max_tokens(provider, model));
    }
    // Anthropic answers 400 above the model's ceiling; an unknown model has none here.
    let ceiling = i64::from(busbar_providers::caps::get_capabilities_for_model(provider, model).max_output);
    if ceiling > 0 {
        max_tokens = max_tokens.min(ceiling);
    }
    req.insert("max_tokens".into(), json!(max_tokens));
    req.remove("max_completion_tokens");

    if let Some(tools) = req
        .get("tools")
        .and_then(Value::as_array)
        .filter(|tools| !tools.is_empty())
    {
        let converted = convert_openai_tools_to_claude(tools);
        req.insert("tools".into(), Value::Array(converted));
    }

    if let Some(choice) = req
        .get("tool_choice")
        .filter(|choice| !choice.is_null())
        .cloned()
    {
        match convert_tool_choice_to_claude(&choice) {
            Some(converted) => req.insert("tool_choice".into(), converted),
            None => req.remove("tool_choice"),
        };
    }

    if let Some(parallel) = req.remove("parallel_tool_calls")
        && parallel == Value::Bool(false)
        && has_claude_tools(&req)
    {
        let choice = with_disabled_parallel_tool_use(req.get("tool_choice"));
        req.insert("tool_choice".into(), choice);
    }

    if let Some(messages) = req
        .get("messages")
        .and_then(Value::as_array)
        .filter(|messages| !messages.is_empty())
    {
        let (system, converted) = convert_openai_messages_to_claude(messages);
        let prefill = busbar_translator::claude::intentional_prefill(&Value::Object(req.clone()));
        let cleaned = cleanup_converted_messages(prefill, converted);
        req.insert("messages".into(), Value::Array(cleaned));
        if !system.is_empty() {
            match req.get("system") {
                Some(Value::String(existing)) if !existing.is_empty() => {
                    let joined = format!("{existing}\n\n{system}");
                    req.insert("system".into(), json!(joined));
                }
                None | Some(Value::Null) => {
                    req.insert("system".into(), json!(system));
                }
                _ => {}
            }
        }
    }

    apply_claude_thinking_display(&mut req);
    apply_claude_thinking_type(&mut req, provider, model, limit_sent);
    sanitize_claude_thinking(&mut req);
    apply_claude_thinking_off_and_tool_choice(&mut req, provider, model);
    enforce_claude_thinking_sampling(&mut req);
    if matches!(provider, "minimax" | "minimax-cn") && model != "MiniMax-M4" {
        req.remove("output_config");
    }
    let mut carried = busbar_translator::claude::carry_structured_output(&Value::Object(req));
    if let Some(object) = carried.as_object_mut() {
        keep_messages_api_keys(object);
    }
    serde_json::to_vec(&carried).unwrap_or_else(|_| body.to_vec())
}

/// Anthropic answers 400 to a key it does not know, and Chat and Responses bodies carry several.
fn keep_messages_api_keys(req: &mut Map<String, Value>) {
    if let Some(stop) = req.remove("stop") {
        let sequences: Vec<Value> = match stop {
            Value::String(text) => vec![Value::String(text)],
            Value::Array(items) => items,
            _ => Vec::new(),
        }
        .into_iter()
        .filter(|item| item.as_str().is_some_and(|text| !text.trim().is_empty()))
        .collect();
        if !sequences.is_empty() {
            req.entry("stop_sequences").or_insert(Value::Array(sequences));
        }
    }
    // OpenAI shares these two names but not their values.
    if let Some(Value::Object(metadata)) = req.get_mut("metadata") {
        // `session_id` is read by the subscription lane for its session header.
        metadata.retain(|key, _| matches!(key.as_str(), "user_id" | "session_id"));
    }
    if req
        .get("metadata")
        .is_some_and(|value| value.as_object().is_none_or(Map::is_empty))
    {
        req.remove("metadata");
    }
    if req
        .get("service_tier")
        .is_some_and(|tier| !matches!(tier.as_str(), Some("auto" | "standard_only")))
    {
        req.remove("service_tier");
    }
    req.retain(|key, _| {
        matches!(
            key.as_str(),
            "model"
                | "messages"
                | "max_tokens"
                | "system"
                | "metadata"
                | "stop_sequences"
                | "stream"
                | "temperature"
                | "top_p"
                | "tools"
                | "tool_choice"
                | "thinking"
                | "service_tier"
                | "cache_control"
                | "container"
                | "context_management"
                | "mcp_servers"
                | "output_config"
                | "output_format"
                | "speed"
                | "inference_geo"
        )
    });
}

fn cleanup_converted_messages(prefill: bool, converted: Vec<Value>) -> Vec<Value> {
    let cleaned = busbar_translator::claude::drop_non_contentful_messages(&converted, prefill);
    if cleaned.is_empty() || cleaned == converted {
        converted
    } else {
        cleaned
    }
}

fn convert_openai_messages_to_claude(messages: &[Value]) -> (String, Vec<Value>) {
    let mut tool_ids = HashMap::<String, String>::new();
    let mut system_parts: Vec<String> = Vec::new();
    let mut intermediate: Vec<Value> = Vec::with_capacity(messages.len());

    for message in messages {
        let Some(message) = message.as_object() else {
            continue;
        };
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();

        if role == "system" || role == "developer" {
            match message.get("content") {
                Some(Value::String(text)) => push_system(&mut system_parts, text),
                Some(Value::Array(blocks)) => {
                    for text in blocks
                        .iter()
                        .filter_map(|block| block.get("text").and_then(Value::as_str))
                    {
                        push_system(&mut system_parts, text);
                    }
                }
                _ => {}
            }
            continue;
        }

        if role == "tool" {
            let id = message
                .get("tool_call_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = sanitize_tool_use_id(id, &mut tool_ids);
            let content = message.get("content").map_or(Value::Null, |content| {
                convert_claude_image_parts(content).into_owned()
            });
            let is_error =
                busbar_translator::claude::tool_result_is_error(&Value::Object(message.clone()));
            intermediate.push(json!({
                "role": "user",
                "content": [{"type":"tool_result","tool_use_id":id,"content":content,"is_error":is_error}],
            }));
            continue;
        }

        if role == "assistant"
            && let Some(calls) = message
                .get("tool_calls")
                .and_then(Value::as_array)
                .filter(|calls| !calls.is_empty())
        {
            let mut blocks: Vec<Value> = Vec::new();
            match message.get("content") {
                Some(Value::String(text)) if !text.is_empty() => {
                    blocks.push(json!({"type":"text","text":text}))
                }
                Some(content @ Value::Array(parts)) if !parts.is_empty() => {
                    if let Value::Array(converted) =
                        convert_claude_image_parts(content).into_owned()
                    {
                        blocks.extend(converted);
                    }
                }
                _ => {}
            }
            for call in calls {
                let Some(call) = call.as_object() else {
                    continue;
                };
                let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                let id = sanitize_tool_use_id(id, &mut tool_ids);
                let function = call.get("function").and_then(Value::as_object);
                let name = function
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mut input = json!({});
                if let Some(arguments) = function
                    .and_then(|function| function.get("arguments"))
                    .and_then(Value::as_str)
                    && !arguments.trim().is_empty()
                    && let Ok(parsed) = serde_json::from_str::<Value>(arguments)
                    && !parsed.is_null()
                {
                    input = parsed;
                }
                blocks.push(json!({"type":"tool_use","id":id,"name":name,"input":input}));
            }
            intermediate.push(json!({"role":"assistant","content":blocks}));
            continue;
        }

        intermediate.push(claude_message(message));
    }

    let intermediate = drop_image_emptied_messages(intermediate);

    let mut merged: Vec<Value> = Vec::with_capacity(intermediate.len());
    for message in intermediate {
        if let Some(previous) = merged.last_mut()
            && previous.get("role") == message.get("role")
        {
            let mut combined = normalize_claude_blocks(previous.get("content"));
            combined.extend(normalize_claude_blocks(message.get("content")));
            previous["content"] = Value::Array(combined);
        } else {
            merged.push(message);
        }
    }
    (system_parts.join("\n\n"), merged)
}

fn push_system(parts: &mut Vec<String>, text: &str) {
    let text = BILLING_HEADER.replace(text, "");
    if !text.trim().is_empty() {
        parts.push(text.into_owned());
    }
}

/// A message reduced to the keys the Messages API accepts.
fn claude_message(message: &Map<String, Value>) -> Value {
    let mut clean = Map::new();
    if let Some(role) = message.get("role") {
        clean.insert("role".into(), role.clone());
    }
    if let Some(content) = message.get("content") {
        let converted = convert_claude_image_parts(content).into_owned();
        if emptied_by_image_drop(content, &converted) {
            clean.insert(IMAGE_EMPTIED_MARKER.into(), json!(true));
        }
        clean.insert("content".into(), converted);
    }
    Value::Object(clean)
}

fn normalize_claude_blocks(content: Option<&Value>) -> Vec<Value> {
    match content {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) if text.is_empty() => Vec::new(),
        Some(Value::String(text)) => vec![json!({"type":"text","text":text})],
        Some(Value::Array(blocks)) => blocks.clone(),
        Some(object @ Value::Object(_)) => vec![object.clone()],
        Some(other) => vec![json!({"type":"text","text":other.to_string()})],
    }
}

/// Removes the messages image conversion emptied; a conversation it would empty completely keeps its turns.
fn drop_image_emptied_messages(messages: Vec<Value>) -> Vec<Value> {
    let mut kept: Vec<Value> = messages
        .iter()
        .filter(|message| message.get(IMAGE_EMPTIED_MARKER).is_none())
        .cloned()
        .collect();
    if kept.is_empty() {
        kept = messages;
    }
    for message in &mut kept {
        if let Some(object) = message.as_object_mut() {
            object.remove(IMAGE_EMPTIED_MARKER);
        }
    }
    kept
}

/// Go `claudeImageBlock`: an OpenAI `image_url` part as a Claude image block; `None` when Claude cannot represent it.
pub fn claude_image_block(part: &Value) -> Option<Value> {
    let url = match part.get("image_url") {
        Some(Value::String(url)) => url.as_str(),
        Some(Value::Object(object)) => object
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        _ => "",
    }
    .trim();
    if let Some(rest) = url.strip_prefix("data:") {
        let (meta, data) = rest.split_once(',')?;
        let (media_type, params) = meta.split_once(';').unwrap_or((meta, ""));
        if params != "base64" || media_type.is_empty() || data.is_empty() {
            return None;
        }
        return Some(
            json!({"type":"image","source":{"type":"base64","media_type":media_type,"data":data}}),
        );
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return Some(json!({"type":"image","source":{"type":"url","url":url}}));
    }
    None
}

/// Go `convertClaudeImageParts`: every `image_url` part of a content array becomes a Claude `image` block;
/// content without one is returned as-is (borrowed). Never mutates its input.
pub fn convert_claude_image_parts(content: &Value) -> Cow<'_, Value> {
    let Value::Array(parts) = content else {
        return Cow::Borrowed(content);
    };
    let is_image = |part: &Value| part.get("type").and_then(Value::as_str) == Some("image_url");
    if !parts.iter().any(is_image) {
        return Cow::Borrowed(content);
    }
    let converted = parts
        .iter()
        .filter_map(|part| {
            if is_image(part) {
                claude_image_block(part)
            } else {
                Some(part.clone())
            }
        })
        .collect();
    Cow::Owned(Value::Array(converted))
}

/// Go `emptiedByImageDrop`: a non-empty array reduced to nothing by the conversion.
pub fn emptied_by_image_drop(before: &Value, after: &Value) -> bool {
    matches!((before, after), (Value::Array(before), Value::Array(after)) if !before.is_empty() && after.is_empty())
}

fn convert_openai_tools_to_claude(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let Some(object) = tool.as_object() else {
                return tool.clone();
            };
            if object.contains_key("name") && object.contains_key("input_schema") {
                return tool.clone();
            }
            if let Some(function) = object.get("function").and_then(Value::as_object) {
                let mut converted = Map::new();
                if let Some(name) = function.get("name").and_then(Value::as_str) {
                    converted.insert("name".into(), json!(name));
                }
                if let Some(description) = function
                    .get("description")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    converted.insert("description".into(), json!(description));
                }
                let schema = function
                    .get("parameters")
                    .filter(|params| !params.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({"type":"object","properties":{}}));
                converted.insert("input_schema".into(), schema);
                if let Some(cache) = object.get("cache_control") {
                    converted.insert("cache_control".into(), cache.clone());
                }
                let strict = object
                    .get("strict")
                    .and_then(Value::as_bool)
                    .or_else(|| function.get("strict").and_then(Value::as_bool));
                if let Some(strict) = strict {
                    converted.insert("strict".into(), json!(strict));
                }
                return Value::Object(converted);
            }
            if let Some(parameters) = object.get("parameters") {
                let mut converted: Map<String, Value> = object
                    .iter()
                    .filter(|(key, _)| *key != "type" && *key != "parameters")
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                converted.insert("input_schema".into(), parameters.clone());
                return Value::Object(converted);
            }
            tool.clone()
        })
        .collect()
}

fn convert_tool_choice_to_claude(choice: &Value) -> Option<Value> {
    match choice {
        Value::Null => None,
        Value::String(text) => Some(match text.as_str() {
            "required" => json!({"type":"any"}),
            "none" => json!({"type":"none"}),
            _ => json!({"type":"auto"}),
        }),
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("function")
                && let Some(name) = object
                    .get("function")
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str)
            {
                return Some(json!({"type":"tool","name":name}));
            }
            Some(choice.clone())
        }
        other => Some(other.clone()),
    }
}

fn has_claude_tools(req: &Map<String, Value>) -> bool {
    req.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty())
}

fn with_disabled_parallel_tool_use(choice: Option<&Value>) -> Value {
    let mut choice = match choice {
        Some(Value::Object(object)) => object.clone(),
        _ => Map::from_iter([("type".to_owned(), json!("auto"))]),
    };
    choice.insert("disable_parallel_tool_use".into(), json!(true));
    Value::Object(choice)
}

/// Go `sanitizeToolUseID`: a tool id valid for `^[a-zA-Z0-9_-]+$`; the mapping is shared across the request.
fn sanitize_tool_use_id(id: &str, mapping: &mut HashMap<String, String>) -> String {
    if id.is_empty() {
        return String::new();
    }
    if let Some(mapped) = mapping.get(id) {
        return mapped.clone();
    }
    let mapped = if id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        id.to_owned()
    } else {
        let digest = Sha256::digest(id.as_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("toolu_{}", &hex[..24])
    };
    mapping.insert(id.to_owned(), mapped.clone());
    mapped
}

/// Go `enforceClaudeThinkingSampling`: temperature is pinned to 1 only when a sampling parameter was sent.
pub fn enforce_claude_thinking_sampling(req: &mut Map<String, Value>) {
    let thinking_on = req
        .get("thinking")
        .and_then(|thinking| thinking.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "enabled" || kind == "adaptive");
    if thinking_on && (req.contains_key("temperature") || req.contains_key("top_p")) {
        req.insert("temperature".into(), json!(1));
        req.remove("top_p");
    }
}

/// Go `applyClaudeThinkingOffAndToolChoice`.
fn apply_claude_thinking_off_and_tool_choice(
    req: &mut Map<String, Value>,
    provider: &str,
    model: &str,
) {
    let caps = busbar_providers::caps::get_capabilities_for_model(provider, model);
    let mut disabled = req
        .get("thinking")
        .and_then(|thinking| thinking.get("type"))
        .and_then(Value::as_str)
        == Some("disabled");

    if disabled && !caps.can_disable_thinking() {
        req.remove("thinking");
        let output = req.entry("output_config").or_insert_with(|| json!({}));
        if let Some(output) = output.as_object_mut() {
            output.entry("effort").or_insert(json!("low"));
        }
        disabled = false;
    }

    if disabled && !caps.thinking_off_type.is_empty() {
        req.insert("thinking".into(), json!({"type": caps.thinking_off_type}));
        if let Some(output) = req.get_mut("output_config").and_then(Value::as_object_mut)
            && matches!(
                output.get("effort").and_then(Value::as_str),
                Some("xhigh" | "max")
            )
        {
            output.insert("effort".into(), json!("high"));
        }
    }

    if !caps.can_force_tool_choice()
        && let Some(choice) = req.get("tool_choice").and_then(Value::as_object)
        && matches!(
            choice.get("type").and_then(Value::as_str),
            Some("any" | "tool")
        )
    {
        let mut graded = Map::from_iter([("type".to_owned(), json!("auto"))]);
        if let Some(parallel) = choice.get("disable_parallel_tool_use") {
            graded.insert("disable_parallel_tool_use".into(), parallel.clone());
        }
        req.insert("tool_choice".into(), Value::Object(graded));
    }
}

/// Go `applyClaudeThinkingDisplay`: folds an OpenAI client's reasoning ask into `thinking.display`.
pub fn apply_claude_thinking_display(req: &mut Map<String, Value>) {
    if req
        .get("thinking")
        .and_then(|thinking| thinking.get("display"))
        .and_then(Value::as_str)
        .is_some_and(|display| !display.is_empty())
    {
        return;
    }
    let display = openai_thinking_display(req);
    if display.is_empty() {
        return;
    }
    if !req.get("thinking").is_some_and(Value::is_object) {
        req.insert("thinking".into(), json!({}));
    }
    req["thinking"]["display"] = json!(display);
}

/// Go `openAIThinkingDisplay`: the Claude display value an OpenAI-shaped body asks for, or `""`.
pub fn openai_thinking_display(req: &Map<String, Value>) -> &'static str {
    if req
        .get("reasoning")
        .and_then(|reasoning| reasoning.get("summary"))
        .and_then(Value::as_str)
        .is_some_and(|summary| !summary.is_empty() && summary != "none")
    {
        return "summarized";
    }
    match req.get("reasoning_effort").and_then(Value::as_str) {
        Some(effort) if !effort.is_empty() => {
            if matches!(
                effort.to_lowercase().as_str(),
                "none" | "off" | "minimal_off"
            ) {
                ""
            } else {
                "summarized"
            }
        }
        _ => "",
    }
}

/// Go `SanitizeClaudeThinking`: reports whether it changed the body.
pub fn sanitize_claude_thinking(req: &mut Map<String, Value>) -> bool {
    let Some(thinking) = req.get_mut("thinking").and_then(Value::as_object_mut) else {
        return false;
    };
    let kind = thinking
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if kind == "disabled" {
        return thinking.remove("display").is_some();
    }
    let Some(display) = thinking
        .get("display")
        .and_then(Value::as_str)
        .filter(|display| !display.is_empty())
    else {
        return false;
    };
    let normalized = display.trim().to_lowercase();
    if normalized == "summarized" || normalized == "omitted" {
        return false;
    }
    if kind == "adaptive" {
        let clamped = if matches!(normalized.as_str(), "none" | "off" | "hidden" | "false") {
            "omitted"
        } else {
            "summarized"
        };
        thinking.insert("display".into(), json!(clamped));
        return true;
    }
    if normalized == "updates" || normalized == "highlights" {
        thinking.insert("display".into(), json!("summarized"));
        return true;
    }
    false
}

fn effort_budget(effort: &str) -> Option<i64> {
    Some(match effort {
        "minimal" => 512,
        "low" => 1024,
        "medium" => 8192,
        "high" => 24576,
        "xhigh" => 32768,
        "max" => 128000,
        _ => return None,
    })
}

fn openai_reasoning_effort(req: &Map<String, Value>) -> String {
    if let Some(effort) = req
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .filter(|effort| !effort.is_empty())
    {
        return effort.to_lowercase();
    }
    req.get("reasoning")
        .and_then(|reasoning| reasoning.get("effort"))
        .and_then(Value::as_str)
        .filter(|effort| !effort.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_default()
}

/// Go `applyClaudeThinkingType`: gives the `thinking` object the `type` the Messages API requires.
fn apply_claude_thinking_type(
    req: &mut Map<String, Value>,
    provider: &str,
    model: &str,
    limit_sent: bool,
) {
    let has_thinking = req.get("thinking").is_some_and(Value::is_object);
    if req
        .get("thinking")
        .and_then(|thinking| thinking.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|kind| !kind.is_empty())
    {
        return;
    }
    let mut effort = openai_reasoning_effort(req);
    match effort.as_str() {
        "none" | "off" | "minimal_off" => {
            if has_thinking {
                req.insert("thinking".into(), json!({"type":"disabled"}));
            }
            return;
        }
        "" => {
            if !has_thinking {
                return;
            }
            effort = "medium".into();
        }
        "auto" => effort = "high".into(),
        _ => {}
    }
    if !has_thinking {
        req.insert("thinking".into(), json!({}));
    }

    let caps = busbar_providers::caps::get_capabilities_for_model(provider, model);
    if caps.thinking_format == "claude-adaptive" {
        let level = match effort.as_str() {
            "minimal" => "low".to_owned(),
            "xhigh"
                if !busbar_providers::caps::get_thinking_levels(provider, model).contains(&"xhigh") =>
            {
                "high".to_owned()
            }
            other => other.to_owned(),
        };
        req["thinking"]["type"] = json!("adaptive");
        let output = req.entry("output_config").or_insert_with(|| json!({}));
        if let Some(output) = output.as_object_mut() {
            output.entry("effort").or_insert(json!(level));
        }
        return;
    }

    let mut budget = effort_budget(&effort).unwrap_or(8192);
    if let Some(range) = &caps.thinking_range {
        if range.min > 0 && budget < i64::from(range.min) {
            budget = i64::from(range.min);
        }
        if range.max > 0 && budget > i64::from(range.max) {
            budget = i64::from(range.max);
        }
    }
    budget = budget.max(MIN_THINKING_BUDGET);

    // budget_tokens must stay below max_tokens: raise max_tokens before shrinking the budget.
    if let Some(mut max_tokens) = req.get("max_tokens").and_then(Value::as_i64) {
        let mut want = budget + THINKING_OUTPUT_HEADROOM;
        if max_tokens < want {
            if caps.max_output > 0 && want > i64::from(caps.max_output) {
                want = i64::from(caps.max_output);
            } else if caps.max_output == 0 && !limit_sent {
                want = max_tokens;
            }
            if want > max_tokens {
                max_tokens = want;
                req.insert("max_tokens".into(), json!(max_tokens));
            }
        }
        if budget >= max_tokens {
            budget = max_tokens - THINKING_OUTPUT_HEADROOM;
        }
    }
    if budget < MIN_THINKING_BUDGET {
        req.remove("thinking");
        return;
    }
    req["thinking"]["type"] = json!("enabled");
    req["thinking"]["budget_tokens"] = json!(budget);
}
