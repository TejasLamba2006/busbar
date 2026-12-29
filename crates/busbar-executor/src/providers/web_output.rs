//! Output shaping shared by the browser-session executors (Gemini/Grok/Perplexity web).
//!
//! These executors produce OpenAI chat chunks and completions; a Claude or Responses
//! client gets the same turn translated on the way out.

use bytes::Bytes;
use busbar_core::sse::SseEvent;
use busbar_core::{ClientFormat, Result};
use busbar_translator::{StreamTranslator, claude, responses, shared::sanitize::own_schema_tools};
use serde_json::Value;

use crate::ExecRequest;
use crate::sse_error::{StreamErrorFormat, build_stream_error};

/// Writes OpenAI chunks in the shape the client asked for.
pub(crate) struct ChunkSink {
    format: ClientFormat,
    translator: Option<Box<dyn StreamTranslator>>,
}

impl ChunkSink {
    pub(crate) fn new(req: &ExecRequest) -> Self {
        let translator: Option<Box<dyn StreamTranslator>> = match req.client_format {
            ClientFormat::Claude => Some(Box::new(
                claude::OpenAiToClaudeStream::new().with_own_schema_tools(own_schema_tools(&req.body)),
            )),
            ClientFormat::Responses => Some(Box::new(responses::ResponsesTranslator::default())),
            _ => None,
        };
        Self { format: req.client_format, translator }
    }

    pub(crate) fn feed(&mut self, chunk: &Value) -> Vec<Bytes> {
        let data = chunk.to_string();
        match self.translator.as_mut() {
            Some(translator) => translator
                .feed(SseEvent::data(data))
                .iter()
                .map(SseEvent::encode)
                .collect(),
            None => vec![SseEvent::data(data).encode()],
        }
    }

    /// Terminal framing: `[DONE]` for chat, the translator's closing events otherwise.
    pub(crate) fn finish(&mut self) -> Vec<Bytes> {
        match self.translator.as_mut() {
            Some(translator) => translator.finish().iter().map(SseEvent::encode).collect(),
            None => vec![Bytes::from_static(b"data: [DONE]\n\n")],
        }
    }

    /// In-band failure for a stream whose HTTP 200 is already on the wire.
    pub(crate) fn error(&self, status: u16, message: &str) -> Bytes {
        let format = if self.format == ClientFormat::Claude {
            StreamErrorFormat::Claude
        } else {
            StreamErrorFormat::OpenAi
        };
        build_stream_error(status, message, format)
    }
}

/// Renders one whole `chat.completion` in the client's format.
pub(crate) fn completion_body(req: &ExecRequest, completion: &Value) -> Result<Bytes> {
    let bytes = match req.client_format {
        ClientFormat::Claude => serde_json::to_vec(&claude::translate_openai_response_to_claude_for(
            completion,
            &own_schema_tools(&req.body),
        ))?,
        ClientFormat::Responses => {
            responses::chat_response_to_responses(&serde_json::to_vec(completion)?)?
        }
        _ => serde_json::to_vec(completion)?,
    };
    Ok(Bytes::from(bytes))
}
