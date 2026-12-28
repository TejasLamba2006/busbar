use std::{
    pin::Pin,
    time::{Duration, Instant},
};

use futures::{Stream, StreamExt, stream};
use busbar_core::{
    Error,
    sse::{SseEvent, SseParser},
};
use serde_json::Value;

use bytes::Bytes;

type RawStream = Pin<Box<dyn Stream<Item = std::result::Result<Bytes, String>> + Send>>;

const MAX_EVENTS: usize = 16;
const MAX_BYTES: usize = 64 * 1024;
const MAX_WAIT: Duration = Duration::from_secs(4 * 60);

const HANDSHAKE: [&str; 5] = [
    "response.created",
    "response.in_progress",
    "response.metadata",
    "codex.rate_limits",
    "codex.response.metadata",
];
#[cfg(test)]
pub(crate) async fn peek(upstream: RawStream, started: Instant) -> Result<RawStream, Error> {
    peek_with_timeout(upstream, started, MAX_WAIT).await
}

pub(crate) async fn peek_with_timeout(
    mut upstream: RawStream,
    started: Instant,
    idle_timeout: Duration,
) -> Result<RawStream, Error> {
    let mut held = Vec::new();
    let mut size = 0;
    let mut handshakes = 0;
    let mut parser = SseParser::new();

    loop {
        if size >= MAX_BYTES || started.elapsed() > MAX_WAIT {
            break;
        }
        let remaining = MAX_WAIT.saturating_sub(started.elapsed());
        let next = tokio::time::timeout(remaining.min(idle_timeout), upstream.next()).await;
        let chunk = match next {
            Err(_) | Ok(None) => break,
            Ok(Some(Err(error))) => return Err(Error::Transport(error)),
            Ok(Some(Ok(chunk))) => chunk,
        };
        size = size.saturating_add(chunk.len());
        let mut release = false;
        for event in parser.push(&chunk) {
            if let Some(error) = refusal(&event) {
                return Err(error);
            }
            let kind = event_kind(&event);
            if kind == "keepalive" {
                continue;
            }
            if HANDSHAKE.contains(&kind.as_str())
                && handshakes < MAX_EVENTS
                && size < MAX_BYTES
                && started.elapsed() <= MAX_WAIT
            {
                handshakes += 1;
            } else {
                release = true;
                break;
            }
        }
        held.push(chunk);
        if release || size >= MAX_BYTES {
            break;
        }
    }
    Ok(Box::pin(
        stream::iter(held.into_iter().map(Ok)).chain(upstream),
    ))
}

fn event_kind(event: &SseEvent) -> String {
    event
        .event
        .clone()
        .filter(|event| !event.is_empty())
        .or_else(|| {
            serde_json::from_str::<Value>(&event.data)
                .ok()?
                .get("type")?
                .as_str()
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

fn refusal(event: &SseEvent) -> Option<Error> {
    let kind = event_kind(event);
    if kind != "error" && kind != "response.failed" {
        return None;
    }
    let value: Value = serde_json::from_str(&event.data).ok()?;
    let error = value
        .get("error")
        .or_else(|| value.pointer("/response/error"));
    let code = error
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let error_type = error
        .and_then(|error| error.get("type"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = error
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let overloaded = code == "server_is_overloaded"
        || error_type == "service_unavailable_error"
        || code == "model_at_capacity"
        || message.to_ascii_lowercase().contains("at capacity")
        || message.to_ascii_lowercase().contains("overloaded");
    if !overloaded {
        return None;
    }
    Some(Error::Upstream {
        status: 503,
        body: message.to_owned(),
    })
}
