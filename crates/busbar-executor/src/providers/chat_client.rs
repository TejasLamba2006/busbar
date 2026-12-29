//! The last hop of a dedicated executor that builds OpenAI chat chunks itself (Kiro, Trae,
//! Windsurf, Perplexity Web, the ACP lanes): each chunk is written to the client in its own wire
//! format as soon as it exists. A Messages client reads Anthropic events, a Responses client reads
//! Responses events, a Chat client reads the chunks as they are.

use bytes::Bytes;
use busbar_core::ClientFormat;
use busbar_core::sse::SseEvent;
use busbar_translator::{StreamTranslator, claude, responses, shared::sanitize::own_schema_tools};
use serde_json::Value;

use crate::ExecRequest;
use crate::sse_error::{SSE_DONE_FRAME, StreamErrorFormat, build_stream_error};

pub(crate) struct ClientWire {
    format: ClientFormat,
    back: Option<Box<dyn StreamTranslator>>,
}

impl ClientWire {
    pub(crate) fn new(req: &ExecRequest) -> Self {
        let back: Option<Box<dyn StreamTranslator>> = match req.client_format {
            ClientFormat::Chat => None,
            ClientFormat::Claude => Some(Box::new(
                claude::OpenAiToClaudeStream::new().with_own_schema_tools(own_schema_tools(&req.body)),
            )),
            ClientFormat::Responses => Some(Box::<responses::ResponsesTranslator>::default()),
        };
        Self { format: req.client_format, back }
    }

    /// The frames one Chat chunk becomes for this client.
    pub(crate) fn chunk(&mut self, chunk: &Value) -> Vec<Bytes> {
        let event = SseEvent::data(chunk.to_string());
        match &mut self.back {
            None => vec![event.encode()],
            Some(back) => back.feed(event).iter().map(SseEvent::encode).collect(),
        }
    }

    /// Ends the stream: `[DONE]` for a Chat client, the translator's terminal events (which a
    /// Messages or Responses client waits for instead of `[DONE]`) for the others.
    pub(crate) fn close(&mut self) -> Vec<Bytes> {
        match &mut self.back {
            None => vec![Bytes::from_static(SSE_DONE_FRAME.as_bytes())],
            Some(back) => {
                let mut out: Vec<Bytes> =
                    back.feed(SseEvent::data("[DONE]")).iter().map(SseEvent::encode).collect();
                out.extend(back.finish().iter().map(SseEvent::encode));
                out
            }
        }
    }

    /// A provider's own error object once frames are out, in the client's error framing.
    pub(crate) fn error_object(&self, error: Value) -> Bytes {
        if self.format == ClientFormat::Claude {
            return Bytes::from(format!(
                "event: error\ndata: {}\n\n",
                serde_json::json!({"type": "error", "error": error})
            ));
        }
        Bytes::from(format!(
            "data: {}\n\n{SSE_DONE_FRAME}",
            serde_json::json!({"error": error})
        ))
    }

    /// A failure once frames are out: the status can no longer change, so it travels in-band.
    pub(crate) fn error(&self, status: u16, message: &str) -> Bytes {
        let format = match self.format {
            ClientFormat::Claude => StreamErrorFormat::Claude,
            _ => StreamErrorFormat::OpenAi,
        };
        build_stream_error(status, message, format)
    }
}

/// A chat completion in the wire format of the client that asked for it.
pub(crate) fn client_document(completion: Value, req: &ExecRequest) -> busbar_core::Result<Value> {
    Ok(match req.client_format {
        ClientFormat::Chat => completion,
        ClientFormat::Claude => {
            claude::translate_openai_response_to_claude_for(&completion, &own_schema_tools(&req.body))
        }
        ClientFormat::Responses => serde_json::from_slice(&responses::chat_response_to_responses(
            &serde_json::to_vec(&completion)?,
        )?)?,
    })
}

/// One `chat.completion.chunk` envelope.
pub(crate) fn chunk(id: &str, created: i64, model: &str, delta: Value, finish: Option<&str>) -> Value {
    serde_json::json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    })
}
