//! The live half of a Zed completion (Go `zedPipeStream`, `zedGeminiStream`): the JSON Lines
//! body is re-framed and translated as it arrives, so the first delta reaches the client before
//! the upstream has sent the second.
//!
//! Zed speaks the wire provider's own dialect inside its JSONL envelope. `front` brings that
//! dialect to Chat chunks and `back` takes Chat chunks to a Messages or Responses client; a
//! dialect the client already speaks needs neither and is relayed as it is.

use async_stream::try_stream;
use bytes::Bytes;
use futures::Stream;
use busbar_core::sse::{SseEvent, SseParser};
use busbar_core::{ClientFormat, Error};
use busbar_translator::{
    StreamTranslator, claude, gemini, responses, shared::sanitize::own_schema_tools,
};
use std::pin::Pin;

use super::response::Delivery;
use super::stream::{JsonlFramer, error_chunk_message};
use crate::sse_error::{StreamErrorFormat, build_stream_error};
use crate::{ByteStream, ExecMetrics};

pub(super) type Upstream = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialect {
    Claude,
    Responses,
    Gemini,
    /// xAI: OpenAI chat chunks.
    Chat,
}

impl Dialect {
    fn of(provider: &str) -> Self {
        match provider {
            "anthropic" => Self::Claude,
            "google" => Self::Gemini,
            "x_ai" => Self::Chat,
            _ => Self::Responses,
        }
    }

    fn is_client_native(self, client: ClientFormat) -> bool {
        matches!(
            (self, client),
            (Self::Claude, ClientFormat::Claude) | (Self::Responses, ClientFormat::Responses)
        )
    }
}

struct Pipe {
    dialect: Dialect,
    front: Option<Box<dyn StreamTranslator>>,
    back: Option<Box<dyn StreamTranslator>>,
    claude_usage: Option<busbar_core::Usage>,
}

impl Pipe {
    fn new(
        dialect: Dialect,
        client: ClientFormat,
        request: &serde_json::Value,
        model: &str,
        api_key_id: &str,
    ) -> Self {
        let front: Option<Box<dyn StreamTranslator>> = if dialect.is_client_native(client) {
            None
        } else {
            match dialect {
                Dialect::Claude => Some(Box::new(claude::ClaudeToOpenAiStream::new())),
                Dialect::Responses => Some(Box::new(
                    crate::providers::codex_stream::CodexStream::default(),
                )),
                Dialect::Gemini => Some(Box::new(gemini::GeminiStreamTranslator::new(
                    gemini::GeminiStreamState {
                        model: model.to_owned(),
                        api_key_id: api_key_id.to_owned(),
                        ..Default::default()
                    },
                    &crate::gemini_stores::GEMINI_STORES,
                ))),
                Dialect::Chat => None,
            }
        };
        let back: Option<Box<dyn StreamTranslator>> = match client {
            ClientFormat::Claude if !dialect.is_client_native(client) => {
                Some(Box::new(
                    claude::OpenAiToClaudeStream::new()
                        .with_own_schema_tools(own_schema_tools(request)),
                ))
            }
            ClientFormat::Responses if !dialect.is_client_native(client) => {
                Some(Box::<responses::ResponsesTranslator>::default())
            }
            _ => None,
        };
        Self {
            dialect,
            front,
            back,
            claude_usage: None,
        }
    }

    fn translates(&self) -> bool {
        self.front.is_some() || self.back.is_some()
    }

    /// Usage the upstream's own events carry, read before translation: a converted reply has
    /// lost the cache counters.
    fn observe(&mut self, event: &SseEvent, metrics: &ExecMetrics) {
        let data = event.data.as_bytes();
        match self.dialect {
            Dialect::Claude => {
                self.claude_usage =
                    claude::accumulate_claude_stream_usage(self.claude_usage.take(), data);
                if let Some(usage) = self.claude_usage {
                    metrics.set_usage(usage);
                }
            }
            Dialect::Responses => {
                if event.data.contains("\"usage\"")
                    && let Some(usage) = responses::parse_responses_usage(data)
                {
                    metrics.set_usage(usage);
                }
            }
            Dialect::Chat => {
                if event.data.contains("\"usage\"")
                    && let Some(usage) = serde_json::from_str::<serde_json::Value>(&event.data)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("usage")
                                .filter(|usage| usage.is_object())
                                .map(claude::parse_openai_usage)
                        })
                {
                    metrics.set_usage(usage);
                }
            }
            Dialect::Gemini => {}
        }
    }

    fn feed(&mut self, event: SseEvent, metrics: &ExecMetrics) -> Vec<SseEvent> {
        let chat = match &mut self.front {
            Some(front) => front.feed(event),
            None => vec![event],
        };
        if self.dialect == Dialect::Gemini
            && let Some(usage) = self.front.as_ref().and_then(|front| front.usage())
        {
            metrics.set_usage(usage);
        }
        match &mut self.back {
            Some(back) => chat
                .into_iter()
                .flat_map(|event| back.feed(event))
                .collect(),
            None => chat,
        }
    }

    fn finish(&mut self, metrics: &ExecMetrics) -> Vec<SseEvent> {
        let mut chat = self
            .front
            .as_mut()
            .map(|front| front.finish())
            .unwrap_or_default();
        if self.dialect == Dialect::Gemini
            && let Some(usage) = self.front.as_ref().and_then(|front| front.usage())
        {
            metrics.set_usage(usage);
        }
        let Some(back) = &mut self.back else {
            return chat;
        };
        chat = chat
            .into_iter()
            .flat_map(|event| back.feed(event))
            .collect();
        chat.extend(back.finish());
        chat
    }
}

fn error_format(client: ClientFormat) -> StreamErrorFormat {
    match client {
        ClientFormat::Claude => StreamErrorFormat::Claude,
        _ => StreamErrorFormat::OpenAi,
    }
}

/// The frames that end a stream Zed reported `failed`. A Chat client reads the error chunk Zed's
/// status became, then `[DONE]`; the other clients cannot take a Chat chunk mid-stream, so they
/// get the in-band error frame of their own format.
fn failure_frames(client: ClientFormat, chunk: &SseEvent, message: &str) -> Vec<Bytes> {
    match client {
        ClientFormat::Chat => vec![
            chunk.encode(),
            Bytes::from_static(crate::sse_error::SSE_DONE_FRAME.as_bytes()),
        ],
        _ => vec![build_stream_error(
            502,
            &format!("{}{message}", super::stream::ERROR_PREFIX),
            error_format(client),
        )],
    }
}

/// Relays `upstream` to a client that wants an event stream.
pub(super) fn relay(mut upstream: Upstream, delivery: &Delivery<'_>) -> ByteStream {
    let Delivery {
        wire,
        client,
        request,
        model,
        api_key_id,
        idle,
        started,
        ..
    } = *delivery;
    let metrics = delivery.metrics.clone();
    let dialect = Dialect::of(&wire.provider);
    let mut pipe = Pipe::new(dialect, client, request, model, api_key_id);
    let claude_passthrough = dialect.is_client_native(client) && client == ClientFormat::Claude;
    let first_timeout = crate::stall::DEFAULT_FIRST_EVENT_TIMEOUT.min(idle);
    Box::pin(try_stream! {
        let mut framer = JsonlFramer::default();
        let mut parser = SseParser::new();
        let (mut saw_frame, mut saw_done, mut saw_terminal) = (false, false, false);
        let mut eof = false;
        while !eof {
            let timeout = if saw_frame { idle } else { first_timeout };
            let events = match crate::stall::next_chunk(&mut upstream, timeout).await {
                Ok(Some(chunk)) => parser.push(&framer.push(&chunk)?),
                Ok(None) => {
                    eof = true;
                    let mut events = parser.push(&framer.finish());
                    events.extend(parser.finish());
                    events
                }
                // A Messages client already holds its full answer once `message_stop` went out.
                Err(_) if claude_passthrough && saw_terminal => break,
                Err(error) => Err(error)?,
            };
            for event in events {
                saw_frame = true;
                metrics.mark_ttft(started);
                if let Some(message) = error_chunk_message(&event.data) {
                    for frame in failure_frames(client, &event, &message) {
                        yield frame;
                    }
                    return;
                }
                saw_done |= event.is_done();
                // `[DONE]` is an OpenAI sentinel; a strict Messages client cannot parse it.
                if claude_passthrough && event.is_done() {
                    continue;
                }
                if !event.is_done()
                    && let Some((status, message)) = crate::sse_inband::detect_inband_error(event.data.as_bytes())
                {
                    yield build_stream_error(status, &message, error_format(client));
                    return;
                }
                pipe.observe(&event, &metrics);
                for out in pipe.feed(event, &metrics) {
                    let encoded = out.encode();
                    saw_terminal |= claude_passthrough
                        && encoded.windows(14).any(|window| window == b"\"message_stop\"");
                    yield encoded;
                }
            }
        }
        if !saw_frame {
            Err(Error::Transport("zed: empty successful upstream stream".into()))?;
        }
        if pipe.translates() {
            for out in pipe.finish(&metrics) {
                yield out.encode();
            }
        } else if claude_passthrough {
            if !saw_terminal {
                yield crate::sse_terminal::abort_frame("", StreamErrorFormat::Claude);
            }
        } else if dialect == Dialect::Chat && !saw_done {
            yield Bytes::from_static(crate::sse_error::SSE_DONE_FRAME.as_bytes());
        }
    })
}
