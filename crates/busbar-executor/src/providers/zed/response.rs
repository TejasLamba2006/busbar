//! Zed's reply for a client that wants one document (Go `zed_response.go`, `zed_google.go`):
//! Zed streams even a non-streaming ask, so the provider-native event stream is folded here and
//! then converted to the client's wire format.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue};
use busbar_core::sse::SseParser;
use busbar_core::{ClientFormat, Error, Result};
use busbar_translator::{claude, gemini, responses, shared::sanitize::own_schema_tools};
use serde_json::{Map, Value, json};

use super::model::Wire;
use super::stream::{looks_like_jsonl, read_all_framed};
use crate::sse_inband::upstream_failure;
use crate::{ExecBody, ExecMetrics, ExecResponse};

const NO_COMPLETION: &str = "upstream event stream carried no completion chunk";

/// Headers for a body this executor rebuilt: the upstream's length, encoding and framing no
/// longer describe it.
pub(super) fn rebuilt_headers(upstream: &HeaderMap, content_type: &'static str) -> HeaderMap {
    let mut headers = upstream.clone();
    for name in [
        http::header::CONTENT_LENGTH,
        http::header::CONTENT_ENCODING,
        http::header::TRANSFER_ENCODING,
        http::header::CONNECTION,
    ] {
        headers.remove(name);
    }
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static(content_type),
    );
    headers
}

/// What a successful Zed reply needs to reach the client, whole or streamed.
pub(super) struct Delivery<'a> {
    pub status: u16,
    pub headers: &'a HeaderMap,
    pub wire: &'a Wire,
    pub client: ClientFormat,
    /// The client's own request body.
    pub request: &'a Value,
    pub model: &'a str,
    pub api_key_id: &'a str,
    pub idle: Duration,
    pub started: Instant,
    pub metrics: Arc<ExecMetrics>,
}

/// Answers from a complete upstream body, which may be one JSON document or a whole stream (Go
/// `zedWriteWhole`).
pub(super) async fn answer(delivery: Delivery<'_>, data: &[u8]) -> Result<ExecResponse> {
    let Delivery {
        status,
        headers: upstream_headers,
        wire,
        client,
        request,
        idle,
        started,
        metrics,
        ..
    } = delivery;
    if !data.is_empty() {
        metrics.mark_ttft(started);
    }
    let single = single_document(&wire.provider, data);
    let framed = || -> Vec<u8> {
        if looks_like_jsonl(data) {
            read_all_framed(data)
        } else {
            data.to_vec()
        }
    };
    let chat = match wire.provider.as_str() {
        "anthropic" => {
            let message = match single {
                Some(message) => message,
                None => aggregate_claude_sse(&framed())?,
            };
            let usage = message.get("usage").filter(|usage| usage.is_object());
            if let Some(usage) = usage {
                metrics.set_usage(claude::parse_claude_usage(usage));
            }
            if client == ClientFormat::Claude {
                return buffered(status, upstream_headers, &message, metrics);
            }
            claude::translate_claude_response_to_openai(&message)
        }
        "google" => {
            let document = match single {
                Some(document) => document,
                None => aggregate_gemini_sse(&framed()).ok_or_else(no_gemini_completion)?,
            };
            let (chat, usage) = gemini::translate_gemini_response_to_openai(
                &document,
                &crate::gemini_stores::GEMINI_STORES,
            )
            .map_err(|_| no_gemini_completion())?;
            metrics.set_usage(usage);
            chat
        }
        "open_ai" => match single {
            Some(document) => {
                let chat = responses_json_to_chat(&document);
                set_chat_usage(&metrics, &chat);
                chat
            }
            None => {
                // A Responses event stream: the shared fold already turns it into the client's
                // document and reads the usage off the terminal event.
                let stream = futures::stream::once(futures::future::ready(Ok::<Bytes, Error>(
                    Bytes::from(framed()),
                )));
                let response = ExecResponse {
                    status,
                    headers: rebuilt_headers(upstream_headers, "application/json"),
                    body: ExecBody::Stream(Box::pin(stream)),
                    metrics,
                };
                return crate::providers::codex::fold_nonstream_response(
                    response,
                    client,
                    &own_schema_tools(request),
                    idle,
                )
                .await;
            }
        },
        _ => {
            let chat = match single {
                Some(chat) => chat,
                None => aggregate_chat_sse(&framed())?,
            };
            set_chat_usage(&metrics, &chat);
            chat
        }
    };
    let converted = match client {
        ClientFormat::Chat => chat,
        ClientFormat::Claude => {
            claude::translate_openai_response_to_claude_for(&chat, &own_schema_tools(request))
        }
        ClientFormat::Responses => serde_json::from_slice(&responses::chat_response_to_responses(
            &serde_json::to_vec(&chat)?,
        )?)?,
    };
    buffered(status, upstream_headers, &converted, metrics)
}

fn buffered(
    status: u16,
    upstream_headers: &HeaderMap,
    document: &Value,
    metrics: Arc<ExecMetrics>,
) -> Result<ExecResponse> {
    Ok(ExecResponse {
        status,
        headers: rebuilt_headers(upstream_headers, "application/json"),
        body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(document)?)),
        metrics,
    })
}

fn no_gemini_completion() -> Error {
    upstream_failure(502, "upstream returned no Gemini completion")
}

fn set_chat_usage(metrics: &ExecMetrics, chat: &Value) {
    if let Some(usage) = chat.get("usage").filter(|usage| usage.is_object()) {
        metrics.set_usage(claude::parse_openai_usage(usage));
    }
}

/// The body as one provider-native document, when it is one rather than an event stream.
fn single_document(provider: &str, data: &[u8]) -> Option<Value> {
    let document: Value = serde_json::from_slice(data).ok()?;
    let object = document.as_object()?;
    let is_document = match provider {
        "anthropic" => object.get("type").and_then(Value::as_str) == Some("message"),
        "google" => object.contains_key("candidates"),
        "open_ai" => {
            object.contains_key("output") || object.get("object") == Some(&json!("response"))
        }
        _ => object.contains_key("choices"),
    };
    is_document.then_some(document)
}

/// The `data` of every event in an SSE body, `[DONE]` aside.
fn sse_payloads(raw: &[u8]) -> Vec<String> {
    let mut parser = SseParser::new();
    let mut events = parser.push(raw);
    events.extend(parser.finish());
    events
        .into_iter()
        .filter(|event| !event.is_done() && !event.data.trim().is_empty())
        .map(|event| event.data)
        .collect()
}

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

fn int(value: Option<&Value>) -> i64 {
    value
        .and_then(Value::as_f64)
        .map_or(0, |number| number as i64)
}

fn merge_usage(into: &mut Map<String, Value>, from: Option<&Value>) {
    if let Some(Value::Object(from)) = from {
        for (key, value) in from {
            into.insert(key.clone(), value.clone());
        }
    }
}

/// Folds an Anthropic event stream into the single Messages document a non-streaming client
/// expects (Go `zedAggregateClaudeSSE`).
pub(super) fn aggregate_claude_sse(raw: &[u8]) -> Result<Value> {
    let (mut id, mut model, mut stop_reason) = (String::new(), String::new(), String::new());
    let mut usage = Map::new();
    let mut blocks: BTreeMap<i64, Map<String, Value>> = BTreeMap::new();
    let mut partials: HashMap<i64, String> = HashMap::new();
    let mut saw_any = false;
    for payload in sse_payloads(raw) {
        let Ok(Value::Object(event)) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        saw_any = true;
        let index = int(event.get("index"));
        match text(event.get("type")) {
            "error" => {
                return Err(Error::Upstream {
                    status: 502,
                    body: payload,
                });
            }
            "message_start" => {
                let message = event.get("message");
                id = text(message.and_then(|m| m.get("id"))).to_owned();
                model = text(message.and_then(|m| m.get("model"))).to_owned();
                merge_usage(&mut usage, message.and_then(|m| m.get("usage")));
            }
            "content_block_start" => {
                let block = event
                    .get("content_block")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                blocks.insert(index, block);
                partials.insert(index, String::new());
            }
            "content_block_delta" => {
                let delta = event.get("delta");
                let kind = text(delta.and_then(|d| d.get("type")));
                let block = blocks
                    .entry(index)
                    .or_insert_with(|| Map::from_iter([("type".to_owned(), json!(kind))]));
                let field = |name: &str| text(delta.and_then(|d| d.get(name))).to_owned();
                let append = |block: &mut Map<String, Value>, key: &str, piece: String| {
                    let joined = format!("{}{piece}", text(block.get(key)));
                    block.insert(key.to_owned(), json!(joined));
                };
                match kind {
                    "text_delta" => append(block, "text", field("text")),
                    "thinking_delta" => append(block, "thinking", field("thinking")),
                    "signature_delta" => {
                        block.insert("signature".into(), json!(field("signature")));
                    }
                    "input_json_delta" => partials
                        .entry(index)
                        .or_default()
                        .push_str(&field("partial_json")),
                    _ => {}
                }
            }
            "content_block_stop" => {
                let input = partials
                    .get(&index)
                    .filter(|partial| !partial.is_empty())
                    .and_then(|partial| serde_json::from_str::<Value>(partial).ok());
                if let (Some(input), Some(block)) = (input, blocks.get_mut(&index)) {
                    block.insert("input".into(), input);
                }
            }
            "message_delta" => {
                let reason = text(event.get("delta").and_then(|d| d.get("stop_reason")));
                if !reason.is_empty() {
                    stop_reason = reason.to_owned();
                }
                merge_usage(&mut usage, event.get("usage"));
            }
            _ => {}
        }
    }
    if !saw_any {
        return Err(upstream_failure(502, NO_COMPLETION));
    }
    let content: Vec<Value> = blocks
        .into_values()
        .map(|mut block| {
            if text(block.get("type")) == "tool_use"
                && block.get("input").is_none_or(Value::is_null)
            {
                block.insert("input".into(), json!({}));
            }
            Value::Object(block)
        })
        .collect();
    let mut message = json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
    });
    if !stop_reason.is_empty() {
        message["stop_reason"] = json!(stop_reason);
    }
    if !usage.is_empty() {
        message["usage"] = Value::Object(usage);
    }
    Ok(message)
}

/// Folds a Gemini event stream into one document (Go `zedAggregateGeminiSSE`). The text is
/// concatenated across the events, not taken from the last one: a thinking model emits the answer
/// first and then a terminal event whose part carries no text. `None` when no event had text.
pub(super) fn aggregate_gemini_sse(raw: &[u8]) -> Option<Value> {
    let mut texts = String::new();
    let mut usage = None;
    let mut finish = String::new();
    let mut role = "model".to_owned();
    let mut has_parts = false;
    for payload in sse_payloads(raw) {
        let Ok(chunk) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        if let Some(metadata) = chunk.get("usageMetadata").filter(|value| !value.is_null()) {
            usage = Some(metadata.clone());
        }
        for candidate in chunk
            .get("candidates")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let content = candidate.get("content");
            let candidate_role = text(content.and_then(|c| c.get("role")));
            if !candidate_role.is_empty() {
                role = candidate_role.to_owned();
            }
            let reason = text(candidate.get("finishReason"));
            if !reason.is_empty() {
                finish = reason.to_owned();
            }
            for part in content
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let thought = part
                    .get("thought")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let part_text = text(part.get("text"));
                if thought || part_text.is_empty() {
                    continue;
                }
                texts.push_str(part_text);
                has_parts = true;
            }
        }
    }
    if !has_parts {
        return None;
    }
    let mut document = json!({
        "candidates": [{
            "content": {"role": role, "parts": [{"text": texts}]},
            "finishReason": finish,
        }],
    });
    if let Some(usage) = usage {
        document["usageMetadata"] = usage;
    }
    Some(document)
}

/// Folds an OpenAI chat-chunk stream (Zed's xAI wire) into a chat completion.
fn aggregate_chat_sse(raw: &[u8]) -> Result<Value> {
    let (mut id, mut model, mut content, mut reasoning) =
        (String::new(), String::new(), String::new(), String::new());
    let mut finish = String::new();
    let mut usage = None;
    let mut calls: BTreeMap<i64, (String, String, String)> = BTreeMap::new();
    let mut saw_any = false;
    for payload in sse_payloads(raw) {
        let Ok(chunk) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        saw_any = true;
        if id.is_empty() {
            id = text(chunk.get("id")).to_owned();
        }
        if model.is_empty() {
            model = text(chunk.get("model")).to_owned();
        }
        if let Some(found) = chunk.get("usage").filter(|usage| usage.is_object()) {
            usage = Some(found.clone());
        }
        let Some(choice) = chunk.pointer("/choices/0") else {
            continue;
        };
        let reason = text(choice.get("finish_reason"));
        if !reason.is_empty() {
            finish = reason.to_owned();
        }
        let delta = choice.get("delta");
        content.push_str(text(delta.and_then(|d| d.get("content"))));
        reasoning.push_str(text(delta.and_then(|d| d.get("reasoning_content"))));
        for call in delta
            .and_then(|d| d.get("tool_calls"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let entry = calls.entry(int(call.get("index"))).or_default();
            let call_id = text(call.get("id"));
            if !call_id.is_empty() {
                entry.0 = call_id.to_owned();
            }
            entry.1.push_str(text(call.pointer("/function/name")));
            entry.2.push_str(text(call.pointer("/function/arguments")));
        }
    }
    if !saw_any {
        return Err(upstream_failure(502, NO_COMPLETION));
    }
    let mut message = json!({"role": "assistant", "content": content});
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if !calls.is_empty() {
        message["tool_calls"] = calls
            .into_values()
            .map(|(id, name, arguments)| {
                json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments}})
            })
            .collect();
    }
    let finish = if finish.is_empty() {
        "stop".to_owned()
    } else {
        finish
    };
    let mut completion = json!({
        "id": id,
        "object": "chat.completion",
        "created": super::auth::now_unix(),
        "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
    });
    if let Some(usage) = usage {
        completion["usage"] = usage;
    }
    Ok(completion)
}

/// Converts a non-streamed Responses object into an OpenAI chat-completion document (Go
/// `zedResponsesJSONToChat`).
pub(super) fn responses_json_to_chat(response: &Value) -> Value {
    let (mut content, mut reasoning) = (String::new(), String::new());
    let mut tool_calls = Vec::new();
    for item in response
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let parts = |key: &str| {
            item.get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        };
        match text(item.get("type")) {
            "message" => parts("content").for_each(|part| content.push_str(text(part.get("text")))),
            "reasoning" => {
                parts("summary").for_each(|part| reasoning.push_str(text(part.get("text"))))
            }
            "function_call" => tool_calls.push(json!({
                "id": text(item.get("call_id")),
                "type": "function",
                "function": {
                    "name": text(item.get("name")),
                    "arguments": text(item.get("arguments")),
                },
            })),
            _ => {}
        }
    }
    let has_tool_calls = !tool_calls.is_empty();
    let mut message = json!({"role": "assistant", "content": content});
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if has_tool_calls {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    let created = super::auth::now_unix();
    let id = match text(response.get("id")) {
        "" => format!(
            "chatcmpl-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(created)
        ),
        id => id.to_owned(),
    };
    let mut completion = json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": responses_finish_reason(response, has_tool_calls),
        }],
    });
    let model = text(response.get("model"));
    if !model.is_empty() {
        completion["model"] = json!(model);
    }
    if let Some(usage) = response.get("usage").filter(|usage| usage.is_object()) {
        let mut chat_usage = Map::new();
        for (from, to) in [
            ("input_tokens", "prompt_tokens"),
            ("output_tokens", "completion_tokens"),
            ("total_tokens", "total_tokens"),
        ] {
            let count = int(usage.get(from));
            if count > 0 {
                chat_usage.insert(to.into(), json!(count));
            }
        }
        if !chat_usage.is_empty() {
            completion["usage"] = Value::Object(chat_usage);
        }
    }
    completion
}

/// Maps a Responses status onto the chat-completions `finish_reason` vocabulary.
fn responses_finish_reason(response: &Value, has_tool_calls: bool) -> &'static str {
    if has_tool_calls {
        "tool_calls"
    } else if text(response.get("status")) == "incomplete" {
        "length"
    } else {
        "stop"
    }
}
