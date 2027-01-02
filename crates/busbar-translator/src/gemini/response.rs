use busbar_core::{Usage, sse::SseEvent};
use serde_json::{Value, json};

use super::{parts::finish_to_openai as finish_reason, stores::GeminiStores};
use crate::StreamTranslator;

/// State retained while translating one Gemini stream.
#[derive(Debug, Default)]
pub struct GeminiStreamState {
    /// OpenAI completion ID shared by emitted chunks.
    pub message_id: String,
    /// Model name returned to the client.
    pub model: String,
    /// Client conversation scope for signature storage.
    pub session_id: String,
    /// API-key scope for signature storage.
    pub api_key_id: String,
    /// Whether first visible delta included the assistant role.
    pub role_sent: bool,
    /// Whether initial empty chunk was emitted.
    pub message_start_sent: bool,
    /// Number of tool-call deltas emitted.
    pub tool_call_count: usize,
    /// Last thought signature observed, inherited by following calls.
    pub last_thought_signature: String,
    /// Last observed usage.
    pub usage: Option<Usage>,
}

/// Converts a Gemini response body into OpenAI chat-completion JSON.
pub fn translate_gemini_response_to_openai(
    body: &Value,
    stores: &dyn GeminiStores,
) -> busbar_core::Result<(Value, Usage)> {
    // A blocked prompt is answered with no candidate at all, only the reason.
    let blocked = json!({"finishReason":"SAFETY"});
    let candidate = body
        .pointer("/candidates/0")
        .or_else(|| prompt_blocked(body).then_some(&blocked))
        .ok_or_else(|| busbar_core::Error::bad_request("no candidates in Gemini response"))?;
    let parts = candidate
        .pointer("/content/parts")
        .and_then(Value::as_array);
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls = Vec::new();
    let mut last_signature = String::new();
    if let Some(parts) = parts {
        for part in parts {
            let signature = part
                .get("thoughtSignature")
                .or_else(|| part.get("thought_signature"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !signature.is_empty() {
                last_signature = signature.to_owned();
            }
            let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
            if !text.is_empty() {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    reasoning.push_str(text);
                } else {
                    content.push_str(text);
                }
            }
            if let Some(call) = part.get("functionCall") {
                let name = super::antigravity::uncloak_tool_name(
                    call.get("name").and_then(Value::as_str).unwrap_or_default(),
                    None,
                );
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("call_{name}_{}", calls.len()));
                let signature = if signature.is_empty() {
                    last_signature.clone()
                } else {
                    signature.to_owned()
                };
                let mut client_id = id.clone();
                if !signature.is_empty() {
                    client_id.push_str("__ts__");
                    client_id.push_str(&signature);
                }
                stores.store_tool_call_name(&client_id, &name, "");
                let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                calls.push(json!({"id":client_id,"type":"function","function":{"name":name,"arguments":serde_json::to_string(&args)?}}));
            }
        }
    }
    let usage = parse_usage(body.get("usageMetadata"));
    let mut message = json!({"role":"assistant","content":content});
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    let mut finish = finish_reason(
        candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    if !calls.is_empty() {
        finish = "tool_calls";
    }
    let response = json!({
        "id": format!("chatcmpl-{}", uuid::Uuid::now_v7()),
        "object":"chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model":"gemini",
        "choices":[{"index":0,"message":message,"finish_reason":finish}],
        "usage":{"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"cached_tokens":usage.cached_tokens,"completion_tokens_details":{"reasoning_tokens":usage.reasoning_tokens}}
    });
    let _ = stores;
    Ok((response, usage))
}

/// Translates one Gemini stream chunk to zero or more OpenAI SSE events.
pub fn translate_gemini_chunk_to_openai(
    chunk: &Value,
    state: &mut GeminiStreamState,
    stores: &dyn GeminiStores,
) -> Vec<SseEvent> {
    let no_candidates = chunk
        .get("candidates")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    let blocked = no_candidates && prompt_blocked(chunk);
    if no_candidates && !blocked && chunk.get("usageMetadata").is_none() {
        return Vec::new();
    }
    if state.message_id.is_empty() {
        state.message_id = format!("chatcmpl-{}", uuid::Uuid::now_v7());
    }
    if state.model.is_empty() {
        state.model = "gemini".into();
    }
    let mut events = Vec::new();
    if !state.message_start_sent {
        state.message_start_sent = true;
        events.push(openai_event(
            state,
            json!({"choices":[{"index":0,"delta":{},"finish_reason":null}]}),
        ));
    }
    if let Some(candidate) = chunk.pointer("/candidates/0") {
        if let Some(parts) = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
        {
            for part in parts {
                let signature = part
                    .get("thoughtSignature")
                    .or_else(|| part.get("thought_signature"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !signature.is_empty() {
                    state.last_thought_signature = signature.to_owned();
                }
                let mut delta = serde_json::Map::new();
                let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
                if !text.is_empty() {
                    delta.insert(
                        if part.get("thought").and_then(Value::as_bool) == Some(true) {
                            "reasoning_content"
                        } else {
                            "content"
                        }
                        .into(),
                        json!(text),
                    );
                }
                if let Some(call) = part.get("functionCall") {
                    let name = super::antigravity::uncloak_tool_name(
                        call.get("name").and_then(Value::as_str).unwrap_or_default(),
                        None,
                    );
                    let id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("call_{name}_{}", state.tool_call_count));
                    let sig = if signature.is_empty() {
                        state.last_thought_signature.clone()
                    } else {
                        signature.to_owned()
                    };
                    stores.store_tool_call_name(&id, &name, &state.session_id);
                    if !sig.is_empty() {
                        stores.store_thought_signature(
                            &id,
                            &sig,
                            &state.session_id,
                            &state.model,
                            &state.api_key_id,
                        );
                    }
                    let client_id = if sig.is_empty() {
                        id
                    } else {
                        format!("{id}__ts__{sig}")
                    };
                    let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    delta.insert("tool_calls".into(), json!([{"index":state.tool_call_count,"id":client_id,"type":"function","function":{"name":name,"arguments":serde_json::to_string(&args).unwrap_or_else(|_| "{}".into())}}]));
                    state.tool_call_count += 1;
                }
                if !delta.is_empty() {
                    if !state.role_sent {
                        delta.insert("role".into(), json!("assistant"));
                        state.role_sent = true;
                    }
                    events.push(openai_event(
                        state,
                        json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                    ));
                }
            }
        }
        if let Some(reason) = candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let mut finish = finish_reason(reason);
            if state.tool_call_count > 0 && finish == "stop" {
                finish = "tool_calls";
            }
            let usage = parse_usage(chunk.get("usageMetadata"));
            state.usage = Some(usage);
            let delta = if state.role_sent {
                json!({})
            } else {
                state.role_sent = true;
                json!({"role":"assistant"})
            };
            events.push(openai_event(state, json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}],"usage":{"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"cached_tokens":usage.cached_tokens,"total_tokens":usage.total()}})));
        }
    }
    if blocked {
        let usage = parse_usage(chunk.get("usageMetadata"));
        state.usage = Some(usage);
        state.role_sent = true;
        events.push(openai_event(state, json!({"choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":"content_filter"}],"usage":{"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"cached_tokens":usage.cached_tokens,"total_tokens":usage.total()}})));
    } else if chunk.get("usageMetadata").is_some() {
        let usage = parse_usage(chunk.get("usageMetadata"));
        state.usage = Some(usage);
        if no_candidates {
            events.push(openai_event(state, json!({"choices":[],"usage":{"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"cached_tokens":usage.cached_tokens,"total_tokens":usage.total()}})));
        }
    }
    events
}

fn prompt_blocked(body: &Value) -> bool {
    body.pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
        .is_some_and(|reason| !reason.is_empty())
}

/// Stream adapter configured with the signature and tool-name store.
pub struct GeminiStreamTranslator<'a> {
    /// Mutable stream state.
    pub state: GeminiStreamState,
    stores: &'a dyn GeminiStores,
}
impl<'a> GeminiStreamTranslator<'a> {
    /// Creates a stream translator.
    pub fn new(state: GeminiStreamState, stores: &'a dyn GeminiStores) -> Self {
        Self { state, stores }
    }
}
impl StreamTranslator for GeminiStreamTranslator<'_> {
    fn feed(&mut self, event: SseEvent) -> Vec<SseEvent> {
        if event.is_done() {
            return vec![SseEvent::data("[DONE]")];
        }
        let Ok(value) = serde_json::from_str::<Value>(&event.data) else {
            return Vec::new();
        };
        translate_gemini_chunk_to_openai(&value, &mut self.state, self.stores)
    }
    fn finish(&mut self) -> Vec<SseEvent> {
        vec![SseEvent::data("[DONE]")]
    }
    fn usage(&self) -> Option<Usage> {
        self.state.usage
    }
}

fn openai_event(state: &GeminiStreamState, mut payload: Value) -> SseEvent {
    payload["id"] = json!(state.message_id);
    payload["object"] = json!("chat.completion.chunk");
    payload["created"] = json!(chrono::Utc::now().timestamp());
    payload["model"] = json!(state.model);
    SseEvent::data(payload.to_string())
}
fn parse_usage(value: Option<&Value>) -> Usage {
    let Some(value) = value else {
        return Usage::default();
    };
    let mut usage = Usage {
        prompt_tokens: value
            .get("promptTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        completion_tokens: value
            .get("candidatesTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cached_tokens: value
            .get("cachedContentTokenCount")
            .and_then(Value::as_u64)
            .filter(|v| *v > 0)
            .or_else(|| value.get("cachedContentToken").and_then(Value::as_u64))
            .unwrap_or(0),
        // A detail of the candidates, so already inside them.
        reasoning_tokens: value
            .pointer("/candidatesTokenDetails/reasoningTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        ..Usage::default()
    };
    if let Some(thoughts) = value.get("thoughtsTokenCount").and_then(Value::as_u64) {
        usage.add_thoughts(thoughts, value.get("totalTokenCount").and_then(Value::as_u64));
    }
    usage
}
