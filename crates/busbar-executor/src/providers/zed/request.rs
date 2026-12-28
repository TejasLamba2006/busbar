//! Zed's request building (Go `zed_request.go`, `zed_google_request.go`): the envelope that wraps
//! the provider-native body, and the per-provider bodies (Anthropic Messages, OpenAI Responses,
//! Gemini, xAI) that go inside it.

use busbar_core::{Error, Result};
use busbar_translator::{claude, gemini};
use serde_json::{Map, Value, json};

use super::model::Wire;

/// The output budget a body gets when the client named none; Anthropic requires a positive
/// `max_tokens`.
const DEFAULT_MAX_OUTPUT_TOKENS: i64 = 4096;
/// The Responses API refuses a longer call id.
const MAX_CALL_ID_LEN: usize = 64;

fn bad(message: String) -> Error {
    Error::bad_request(message)
}

fn as_int(value: Option<&Value>) -> i64 {
    value
        .and_then(Value::as_f64)
        .map_or(0, |number| number as i64)
}

fn parse_object(body: &[u8], what: &str) -> Result<Map<String, Value>> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(bad(format!("zed: parse {what}: body is not a JSON object"))),
        Err(error) => Err(bad(format!("zed: parse {what}: {error}"))),
    }
}

/// Wraps an OpenAI chat-completions request in Zed's envelope (Go `BuildZedCompletionBody`).
/// `thread_id`, when non-empty, groups the turn with the rest of its Zed session. `api_key_id`
/// scopes the Gemini thought-signature lookup so two keys on one account never replay each
/// other's signature. `claude_native` says `openai_request` is already a Messages body.
pub(super) fn build_completion_body(
    openai_request: &[u8],
    wire: &Wire,
    thread_id: &str,
    api_key_id: &str,
    claude_native: bool,
) -> Result<Vec<u8>> {
    let trimmed = openai_request.trim_ascii();
    if trimmed.is_empty() {
        return Err(bad("zed: empty request body".into()));
    }
    if wire.provider.is_empty() || wire.model.is_empty() {
        return Err(bad("zed: envelope needs a provider and a model".into()));
    }
    let provider_request = match wire.provider.as_str() {
        "anthropic" => claude_provider_request(trimmed, &wire.model, claude_native)?,
        "open_ai" => responses_provider_request(trimmed, &wire.model)?,
        "google" => google_provider_request(trimmed, &wire.model, api_key_id)?,
        // xAI is OpenAI-shaped on Zed's wire: the client body as-is with the catalogue model id and
        // upstream-forced streaming.
        "x_ai" => {
            let mut body = parse_object(trimmed, "x_ai provider request")?;
            body.insert("model".into(), json!(wire.model));
            body.insert("stream".into(), json!(true));
            body
        }
        other => return Err(bad(format!("zed: unsupported wire provider {other:?}"))),
    };
    let mut envelope = Map::new();
    envelope.insert("provider".into(), json!(wire.provider));
    envelope.insert("model".into(), json!(wire.model));
    envelope.insert("provider_request".into(), Value::Object(provider_request));
    let prompt_id = serde_json::from_slice::<Value>(trimmed)
        .ok()
        .and_then(|body| body.get("prompt_id")?.as_str().map(str::to_owned))
        .filter(|id| !id.is_empty());
    if let Some(prompt_id) = prompt_id {
        envelope.insert("prompt_id".into(), json!(prompt_id));
    }
    let thread_id = thread_id.trim();
    if !thread_id.is_empty() {
        envelope.insert("thread_id".into(), json!(thread_id));
    }
    serde_json::to_vec(&Value::Object(envelope))
        .map_err(|error| Error::Internal(format!("zed: marshal completion envelope: {error}")))
}

/// Whether a body is already a Claude Messages request rather than an OpenAI chat one; converting
/// it again would double-encode it.
pub(super) fn body_is_claude(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|probe| {
            let object = probe.as_object()?;
            Some(object.contains_key("anthropic_version") || object.contains_key("system"))
        })
        .unwrap_or(false)
}

/// The Anthropic Messages body nested in the envelope. The OpenAI→Claude conversion is the
/// shared one, so tools, tool_choice, system extraction and the alternating-role invariant behave
/// as on every other Claude-shaped lane. The lane id `zed` (not the wire provider `anthropic`) is
/// consulted for the thinking shape: capabilities pin claude-haiku-5-5 to adaptive thinking here.
pub(super) fn claude_provider_request(
    body: &[u8],
    model: &str,
    native: bool,
) -> Result<Map<String, Value>> {
    let converted;
    let claude_body = if native {
        body
    } else {
        converted = crate::claude_messages::ensure_claude_messages_for(body, "zed", model);
        &converted
    };
    let mut body = parse_object(claude_body, "claude provider request")?;
    body.insert("model".into(), json!(model));
    // Zed streams every completion; a non-streaming client is served from the aggregated stream.
    body.insert("stream".into(), json!(true));
    body.remove("stream_options");
    if as_int(body.get("max_tokens")) <= 0 {
        body.insert("max_tokens".into(), json!(DEFAULT_MAX_OUTPUT_TOKENS));
    }
    // Anthropic rejects any temperature but 1 on a thinking request, and editors send one on
    // every turn: the knob is dropped rather than forwarded as a value the backend refuses.
    body.remove("temperature");
    // The Messages API requires content to be an array of blocks; the shared converter leaves a
    // plain string alone on the plain-text path.
    if let Some(Value::Array(messages)) = body.get_mut("messages") {
        for message in messages.iter_mut().filter_map(Value::as_object_mut) {
            normalize_claude_content(message);
        }
    }
    Ok(body)
}

/// Rewrites a message's content into the block array the Messages API requires. Zed
/// re-serializes the body through a strict struct and answers "missing field `is_error`" when a
/// tool_result omits it, so every tool_result carries the field.
fn normalize_claude_content(message: &mut Map<String, Value>) {
    let Some(content) = message.get_mut("content") else {
        return;
    };
    match content {
        Value::String(text) if text.is_empty() => *content = json!([]),
        Value::String(text) => *content = json!([{"type": "text", "text": text}]),
        Value::Array(blocks) => {
            for block in blocks.iter_mut() {
                if let Value::String(text) = block {
                    *block = json!({"type": "text", "text": text});
                } else if block.get("type").and_then(Value::as_str) == Some("tool_result")
                    && block.get("is_error").is_none()
                {
                    let is_error = claude::tool_result_is_error(block);
                    block["is_error"] = json!(is_error);
                }
            }
        }
        _ => {}
    }
}

/// The OpenAI Responses body nested in the envelope: the Chat→Responses transform every strict
/// Responses upstream uses, with tool schemas cleaned, system turns lifted into `instructions`
/// and call ids clamped.
fn responses_provider_request(chat: &[u8], model: &str) -> Result<Map<String, Value>> {
    let mut chat = parse_object(chat, "responses provider request")?;
    if let Some(Value::Array(tools)) = chat.get("tools") {
        let (tools, _) = busbar_translator::shared::tool_schema::normalize_tool_schemas("zed", tools);
        chat.insert("tools".into(), Value::Array(tools));
    }
    let Value::Object(mut body) = crate::chat_request_to_responses(&Value::Object(chat)) else {
        return Err(bad("zed: build responses provider request".into()));
    };
    if let Some(Value::Array(tools)) = body.get_mut("tools") {
        for tool in tools.iter_mut().filter_map(Value::as_object_mut) {
            normalize_tool_parameters(tool);
        }
    }
    if let Some(Value::Array(items)) = body.get_mut("input") {
        for item in items.iter_mut().filter_map(Value::as_object_mut) {
            if matches!(
                item.get("type").and_then(Value::as_str),
                Some("function_call" | "function_call_output")
            ) && let Some(Value::String(id)) = item.get_mut("call_id")
            {
                clamp_call_id(id);
            }
        }
    }
    // The envelope carries the exact catalogue id the client asked for.
    body.insert("model".into(), json!(model));
    body.insert("stream".into(), json!(true));
    Ok(body)
}

/// A function tool's schema is an object with `properties`, even when the client sent less.
fn normalize_tool_parameters(tool: &mut Map<String, Value>) {
    let parameters = tool.entry("parameters").or_insert_with(|| json!({}));
    if let Value::Object(schema) = parameters {
        schema.entry("type").or_insert_with(|| json!("object"));
        schema.entry("properties").or_insert_with(|| json!({}));
    }
}

fn clamp_call_id(id: &mut String) {
    if id.len() > MAX_CALL_ID_LEN {
        let mut end = MAX_CALL_ID_LEN;
        while !id.is_char_boundary(end) {
            end -= 1;
        }
        id.truncate(end);
    }
}

/// The Google (Gemini) body nested in the envelope: `contents` with `parts` and the settings under
/// `generationConfig`, which the shared OpenAI→Gemini converter already produces. `api_key_id`
/// scopes the thought-signature lookup; Zed sends no session header of its own.
pub(super) fn google_provider_request(
    openai_body: &[u8],
    model: &str,
    api_key_id: &str,
) -> Result<Map<String, Value>> {
    let request: Value = serde_json::from_slice(openai_body)
        .map_err(|error| bad(format!("zed: convert request to gemini: {error}")))?;
    let context = gemini::GeminiContext {
        stores: &crate::gemini_stores::GEMINI_STORES,
        caps: &gemini::ProviderCaps,
        thinking: &gemini::ProviderThinkingPlanner,
        session_id: "",
        api_key_id,
    };
    let Value::Object(mut body) = gemini::translate_openai_to_gemini(&request, &context)? else {
        return Err(bad("zed: parse gemini provider request".into()));
    };
    body.insert("model".into(), json!(model));
    body.insert("stream".into(), json!(true));
    // The output budget lives in the generation config, not at the top level.
    let config = body.entry("generationConfig").or_insert_with(|| json!({}));
    if let Value::Object(config) = config {
        config
            .entry("maxOutputTokens")
            .or_insert_with(|| json!(DEFAULT_MAX_OUTPUT_TOKENS));
    }
    Ok(body)
}
