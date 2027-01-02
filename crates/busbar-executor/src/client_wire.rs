//! The one place that makes an answer match the wire the client speaks. Executors read a provider in
//! Chat Completions or Responses; a Messages or Responses client still has to get its own format.

use std::sync::Arc;

use async_stream::try_stream;
use bytes::Bytes;
use futures::StreamExt;
use busbar_core::{ClientFormat, Result, sse::SseParser};
use busbar_translator::{StreamTranslator, claude, responses, shared::sanitize::OwnSchemaTools};
use serde_json::Value;

use crate::{ByteStream, ExecBody, ExecRequest, ExecResponse, claude_wire::Chain, providers::codex_stream::CodexStream};

/// The request as a Chat Completions body, whatever the client spoke.
pub(crate) fn chat_body(req: &ExecRequest) -> Result<Value> {
    Ok(match req.client_format {
        ClientFormat::Chat => req.body.clone(),
        ClientFormat::Claude => {
            claude::translate_claude_to_openai_request_for(&req.body, &req.provider, &req.model)
        }
        ClientFormat::Responses => serde_json::from_slice(
            &responses::responses_to_chat_request(&serde_json::to_vec(&req.body)?)?.body,
        )?,
    })
}

/// The request as a Responses body. A body already in that dialect only gets normalized.
pub(crate) fn responses_body(req: &ExecRequest) -> Result<Value> {
    if req.client_format == ClientFormat::Claude && req.body.get("input").is_none() {
        return Ok(crate::chat_request_to_responses(&chat_body(req)?));
    }
    Ok(crate::chat_request_to_responses(&req.body))
}

#[derive(Clone, Copy, PartialEq)]
enum Wire {
    Chat,
    Responses,
    Other,
}

fn wire_of(value: &Value) -> Wire {
    if value.get("choices").is_some_and(Value::is_array) {
        Wire::Chat
    } else if value["object"] == "response"
        || value["type"].as_str().is_some_and(|kind| kind.starts_with("response."))
    {
        Wire::Responses
    } else {
        Wire::Other
    }
}

fn translator(
    wire: Wire,
    client: ClientFormat,
    provider: &str,
    model: &str,
    own_tools: OwnSchemaTools,
) -> Option<Box<dyn StreamTranslator>> {
    let messages = || {
        claude::OpenAiToClaudeStream::new()
            .with_pricing(claude::PricingSeed::new(
                provider,
                model,
                Arc::new(busbar_policy::pricing::WireCostEstimator),
            ))
            .with_own_schema_tools(own_tools)
    };
    match (wire, client) {
        (Wire::Chat, ClientFormat::Claude) => Some(Box::new(messages())),
        (Wire::Responses, ClientFormat::Claude) => Some(Box::new(Chain(vec![
            Box::new(CodexStream::default()),
            Box::new(messages()),
        ]))),
        (Wire::Chat, ClientFormat::Responses) => Some(Box::new(responses::ResponsesTranslator::new(model, true))),
        _ => None,
    }
}

/// Converts a successful answer that is not in the client's wire; everything else passes untouched.
pub fn fit_client_wire(
    mut response: ExecResponse,
    client: ClientFormat,
    provider: &str,
    model: &str,
    own_tools: OwnSchemaTools,
) -> Result<ExecResponse> {
    if client == ClientFormat::Chat || !(200..300).contains(&response.status) {
        return Ok(response);
    }
    response.body = match response.body {
        ExecBody::Buffered(bytes) => ExecBody::Buffered(fit_document(bytes, client, &own_tools)?),
        ExecBody::Stream(stream) => {
            ExecBody::Stream(fit_stream(stream, client, provider.to_owned(), model.to_owned(), own_tools))
        }
    };
    Ok(response)
}

fn fit_document(bytes: Bytes, client: ClientFormat, own_tools: &OwnSchemaTools) -> Result<Bytes> {
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(bytes);
    };
    let converted = match (wire_of(&value), client) {
        (Wire::Chat, ClientFormat::Claude) => {
            serde_json::to_vec(&claude::translate_openai_response_to_claude_for(&value, own_tools))?
        }
        (Wire::Responses, ClientFormat::Claude) => serde_json::to_vec(
            &claude::translate_openai_response_to_claude_for(
                &crate::openai_response::responses_to_chat(&value),
                own_tools,
            ),
        )?,
        (Wire::Chat, ClientFormat::Responses) => responses::chat_response_to_responses(&bytes)?,
        _ => return Ok(bytes),
    };
    Ok(converted.into())
}

fn fit_stream(
    mut source: ByteStream,
    client: ClientFormat,
    provider: String,
    model: String,
    own_tools: OwnSchemaTools,
) -> ByteStream {
    Box::pin(try_stream! {
        let mut parser = SseParser::new();
        // Chunks wait here only until the first JSON event tells which wire the stream is in.
        let mut held = Vec::new();
        let mut events = Vec::new();
        let mut convert = None;
        while let Some(chunk) = source.next().await {
            let chunk = chunk?;
            events.extend(parser.push(&chunk));
            held.push(chunk);
            if let Some(value) = events.iter().find_map(|event| serde_json::from_str::<Value>(&event.data).ok()) {
                convert = translator(wire_of(&value), client, &provider, &model, own_tools);
                break;
            }
        }
        let Some(mut convert) = convert else {
            for chunk in held { yield chunk; }
            while let Some(chunk) = source.next().await { yield chunk?; }
            return;
        };
        drop(held);
        loop {
            for event in events.drain(..) {
                // A failure frame must reach the client, and nothing may close the turn after it.
                if let Some(message) = failure_message(&event.data) {
                    yield crate::executors::stream_failure(client, 502, &message);
                    while let Some(chunk) = source.next().await { chunk?; }
                    return;
                }
                for out in convert.feed(event) { yield out.encode(); }
            }
            let Some(chunk) = source.next().await else { break };
            events = parser.push(&chunk?);
        }
        for event in parser.finish() {
            for out in convert.feed(event) { yield out.encode(); }
        }
        for out in convert.finish() { yield out.encode(); }
    })
}

/// The message of an in-band failure frame in any of the three wires.
fn failure_message(data: &str) -> Option<String> {
    if !data.contains("\"error\"") {
        return None;
    }
    let value: Value = serde_json::from_str(data).ok()?;
    let error = value
        .get("error")
        .or_else(|| value.pointer("/response/error"))
        .filter(|error| !error.is_null())?;
    Some(error.get("message").and_then(Value::as_str).unwrap_or("upstream stream failed").to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn a_failure_frame_survives_the_refit_and_nothing_closes_the_turn() {
        for client in [ClientFormat::Claude, ClientFormat::Responses] {
            let text = fitted(
                &[
                    "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"half\"}}]}\n\n",
                    "data: {\"error\":{\"message\":\"cut\"}}\n\n",
                ],
                client,
            )
            .await;
            assert!(text.contains("cut"), "{client:?}: {text}");
            assert!(!text.contains("message_stop") && !text.contains("response.completed"), "{client:?}: {text}");
        }
    }

    async fn fitted(frames: &'static [&'static str], client: ClientFormat) -> String {
        let source: ByteStream = Box::pin(futures::stream::iter(frames.iter().map(|frame| Ok(Bytes::from_static(frame.as_bytes())))));
        let chunks: Vec<_> =
            fit_stream(source, client, "gemini".into(), "m".into(), Default::default()).collect().await;
        chunks.into_iter().map(|chunk| String::from_utf8(chunk.unwrap().to_vec()).unwrap()).collect()
    }

    const CHAT: &[&str] = &[
        ": keepalive\n\n",
        "data: {\"id\":\"c\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hel",
        "lo\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
    ];

    #[tokio::test]
    async fn chat_chunks_reach_each_client_in_its_own_wire() {
        let messages = fitted(CHAT, ClientFormat::Claude).await;
        for want in ["message_start", "\"text\":\"hello\"", "message_stop"] {
            assert!(messages.contains(want), "{messages}");
        }
        assert!(!messages.contains("choices"), "{messages}");
        let responses = fitted(CHAT, ClientFormat::Responses).await;
        assert!(responses.contains("response.completed") && !responses.contains("choices"), "{responses}");
    }

    #[tokio::test]
    async fn a_stream_already_in_the_clients_wire_is_not_touched() {
        const MESSAGES: &[&str] = &["event: message_start\ndata: {\"type\":\"message_start\"}\n\n", "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"];
        assert_eq!(fitted(MESSAGES, ClientFormat::Claude).await, MESSAGES.concat());
        const ERROR: &[&str] = &["data: {\"error\":{\"message\":\"no\"}}\n\n"];
        assert_eq!(fitted(ERROR, ClientFormat::Claude).await, ERROR.concat());
    }
}
