//! Delivery of one ACP turn (Go `opencodeACPStream`, `ForwardAGYACP`): the agent's events become
//! OpenAI chat chunks as they arrive, or one completion for a client that did not ask for a stream.
//! Dropping the stream drops the turn, which kills the agent process tree.

use std::sync::Arc;

use async_stream::try_stream;
use bytes::Bytes;
use http::HeaderMap;
use busbar_core::{ClientFormat, Error, Result};
use serde_json::{Value, json};

use super::chat_client::{ClientWire, chunk, client_document};
use crate::acp::{self, UpdateKind};
use crate::sse_error::StreamErrorFormat;
use crate::{ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse};

/// How a provider names its turns and reports its failures.
pub(crate) struct Lane {
    pub id_prefix: &'static str,
    pub model: String,
}

fn tool_call_json(call: &acp::McpCall) -> Value {
    json!({"id": call.id, "type": "function", "function": {"name": call.name, "arguments": call.args.to_string()}})
}

fn estimate(req: &ExecRequest, text: &str) -> busbar_core::Usage {
    crate::usage_estimate::from_body_and_content(&req.body, text)
}

fn error_format(client: ClientFormat) -> StreamErrorFormat {
    match client {
        ClientFormat::Claude => StreamErrorFormat::Claude,
        _ => StreamErrorFormat::OpenAi,
    }
}

pub(crate) async fn deliver(
    mut turn: acp::Turn,
    req: &ExecRequest,
    lane: Lane,
    map_error: impl Fn(String) -> Error,
) -> Result<ExecResponse> {
    let metrics = Arc::new(ExecMetrics::default());
    let id = format!("chatcmpl-{}-{}", lane.id_prefix, uuid::Uuid::now_v7());
    let created = chrono::Utc::now().timestamp();
    let (client_format, started) = (req.client_format, req.started);
    if !req.stream {
        let (mut text, mut thinking, mut calls) = (String::new(), String::new(), Vec::new());
        let outcome = loop {
            match turn.next().await {
                Ok(Some(event)) => {
                    metrics.mark_ttft(started);
                    match event.kind {
                        UpdateKind::Text => text.push_str(&event.text),
                        UpdateKind::Thinking => thinking.push_str(&event.text),
                        UpdateKind::ToolCall => {
                            calls.extend(event.tool_call.as_ref().map(tool_call_json));
                        }
                        _ => {}
                    }
                }
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        turn.close().await;
        outcome.map_err(&map_error)?;
        let usage = estimate(req, &text);
        metrics.set_usage(usage);
        let finish = if calls.is_empty() { "stop" } else { "tool_calls" };
        let mut message = json!({"role": "assistant", "content": text});
        if !thinking.is_empty() {
            message["reasoning_content"] = json!(thinking);
        }
        if !calls.is_empty() {
            message["tool_calls"] = Value::Array(calls);
        }
        let completion = json!({
            "id": id, "object": "chat.completion", "created": created, "model": lane.model,
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": {"prompt_tokens": usage.prompt_tokens, "completion_tokens": usage.completion_tokens, "total_tokens": usage.total()},
        });
        let completion = client_document(completion, client_format)?;
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
        return Ok(ExecResponse {
            status: 200,
            headers,
            body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&completion)?)),
            metrics,
        });
    }
    let stream_metrics = metrics.clone();
    let body = req.body.clone();
    let stream: ByteStream = Box::pin(try_stream! {
        let mut wire = ClientWire::new(client_format);
        for frame in wire.chunk(&chunk(&id, created, &lane.model, json!({"role": "assistant"}), None)) {
            yield frame;
        }
        let (mut text, mut calls) = (String::new(), Vec::new());
        loop {
            let event = match turn.next().await {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(error) => {
                    // The status is committed: the failure travels in-band, classified the way Go
                    // classifies a stream abort.
                    turn.close().await;
                    yield crate::sse_terminal::abort_frame(&error, error_format(client_format));
                    return;
                }
            };
            let delta = match event.kind {
                UpdateKind::Text if !event.text.is_empty() => {
                    text.push_str(&event.text);
                    json!({"content": event.text})
                }
                UpdateKind::Thinking if !event.text.is_empty() => json!({"reasoning_content": event.text}),
                UpdateKind::ToolCall => {
                    calls.extend(event.tool_call.as_ref().map(tool_call_json));
                    continue;
                }
                _ => continue,
            };
            stream_metrics.mark_ttft(started);
            for frame in wire.chunk(&chunk(&id, created, &lane.model, delta, None)) {
                yield frame;
            }
        }
        turn.close().await;
        let finish = if calls.is_empty() { "stop" } else { "tool_calls" };
        for (index, call) in calls.iter().enumerate() {
            let item = json!({"index": index, "id": call["id"], "type": "function", "function": call["function"]});
            for frame in wire.chunk(&chunk(&id, created, &lane.model, json!({"tool_calls": [item]}), None)) {
                yield frame;
            }
        }
        for frame in wire.chunk(&chunk(&id, created, &lane.model, json!({}), Some(finish))) {
            yield frame;
        }
        for frame in wire.close() {
            yield frame;
        }
        stream_metrics.set_usage(crate::usage_estimate::from_body_and_content(&body, &text));
    });
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    Ok(ExecResponse {
        status: 200,
        headers,
        body: ExecBody::Stream(stream),
        metrics,
    })
}
