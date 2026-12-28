use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::{Stream, StreamExt};
use std::pin::Pin;

const HOLD_WINDOW: Duration = Duration::from_millis(750);
const HOLD_LIMIT: usize = 64 * 1024;
const MAX_EARLY_RETRIES: usize = 4;

#[derive(Debug)]
pub struct HoldbackBuffer {
    started: Option<Instant>,
    held: Vec<u8>,
    committed: bool,
}

impl Default for HoldbackBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl HoldbackBuffer {
    pub fn new() -> Self {
        Self {
            started: None,
            held: Vec::new(),
            committed: false,
        }
    }
    pub fn push(&mut self, chunk: &[u8]) -> Option<Vec<u8>> {
        if self.committed {
            return Some(chunk.to_vec());
        }
        let started = *self.started.get_or_insert_with(Instant::now);
        self.held.extend_from_slice(chunk);
        if self.held.len() >= HOLD_LIMIT || started.elapsed() >= HOLD_WINDOW {
            self.committed = true;
            return Some(std::mem::take(&mut self.held));
        }
        None
    }
    pub fn peek_buffered(&self) -> &[u8] {
        &self.held
    }
    fn deadline(&self) -> Option<tokio::time::Instant> {
        self.started
            .map(tokio::time::Instant::from_std)
            .map(|started| started + HOLD_WINDOW)
    }
    pub fn flush(&mut self) -> Vec<u8> {
        self.committed = true;
        std::mem::take(&mut self.held)
    }
    pub fn discard(&mut self) {
        self.held.clear();
        self.started = None;
        self.committed = false;
    }
    pub fn committed(&self) -> bool {
        self.committed
    }
}

pub(crate) type RecoveryStream = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

async fn reopen_stream(builder: Option<&reqwest::RequestBuilder>) -> Option<RecoveryStream> {
    let response = builder?.try_clone()?.send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    Some(Box::pin(
        response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|error| read_error_text(&error))),
    ))
}

/// A body read error with its whole cause chain: reqwest's own text is only "error decoding
/// response body", the truncation (`unexpected EOF`, `connection reset`) sits in its sources.
pub(crate) fn read_error_text(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

pub(crate) fn recover_stream<S>(
    initial: S,
    reopen: Option<reqwest::RequestBuilder>,
) -> RecoveryStream
where
    S: Stream<Item = Result<Bytes, String>> + Send + 'static,
{
    if reopen.is_none() {
        return Box::pin(initial);
    }
    use async_stream::stream;
    let mut current: RecoveryStream = Box::pin(initial);
    Box::pin(stream! {
        let mut held = HoldbackBuffer::new();
        let mut retries = 0;
        loop {
            let next = if held.committed() || held.peek_buffered().is_empty() {
                current.next().await
            } else {
                let deadline = held.deadline().expect("nonempty holdback has a deadline");
                tokio::select! {
                    item = current.next() => item,
                    _ = tokio::time::sleep_until(deadline) => {
                        let bytes = held.flush();
                        if !bytes.is_empty() { yield Ok(Bytes::from(bytes)); }
                        continue;
                    }
                }
            };
            match next {
                Some(Ok(chunk)) => {
                    if let Some(bytes) = held.push(&chunk) && !bytes.is_empty() { yield Ok(Bytes::from(bytes)); }
                }
                Some(Err(error)) => {
                    let retryable = retryable_read_error(&error);
                    if !retryable {
                        let bytes = held.flush();
                        if !bytes.is_empty() { yield Ok(Bytes::from(bytes)); }
                        yield Err(error);
                        break;
                    }
                    if !held.committed() && retries < MAX_EARLY_RETRIES && !has_terminal_marker(held.peek_buffered())
                        && let Some(next) = reopen_stream(reopen.as_ref()).await {
                        retries += 1;
                        held.discard();
                        current = next;
                        continue;
                    }
                    let bytes = held.flush();
                    if !bytes.is_empty() { yield Ok(Bytes::from(bytes)); }
                    yield Err(error);
                    break;
                }
                None => {
                    if !held.committed() && retries < MAX_EARLY_RETRIES && !has_terminal_marker(held.peek_buffered())
                        && let Some(next) = reopen_stream(reopen.as_ref()).await {
                        retries += 1;
                        held.discard();
                        current = next;
                        continue;
                    }
                    let bytes = held.flush();
                    if !bytes.is_empty() { yield Ok(Bytes::from(bytes)); }
                    break;
                }
            }
        }
    })
}

fn has_terminal_marker(bytes: &[u8]) -> bool {
    [
        b"[DONE]".as_slice(),
        b"message_stop",
        b"response.completed",
        b"response.failed",
        b"response.incomplete",
        b"\"finishReason\":\"",
        b"\"finishReason\": \"",
    ]
    .iter()
    .any(|marker| bytes.windows(marker.len()).any(|window| window == *marker))
}

fn retryable_read_error(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    if error.contains("canceled") || error.contains("cancelled") {
        return false;
    }
    [
        "unexpected eof",
        "connection closed before message completed",
        "connection reset",
        "broken pipe",
        "terminated",
        "socket hang up",
        "no such host",
        "timed out",
        "timeout",
        "deadline exceeded",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holdback_buffer_commits_on_byte_cap() {
        let mut buffer = HoldbackBuffer::new();
        let chunk = vec![b'x'; HOLD_LIMIT];
        assert_eq!(buffer.push(&chunk).unwrap(), chunk);
        assert!(buffer.committed());
    }

    #[test]
    fn holdback_buffer_discard_drops_without_commit() {
        let mut buffer = HoldbackBuffer::new();
        assert_eq!(buffer.push(b"held"), None);
        buffer.discard();
        assert!(buffer.peek_buffered().is_empty());
        assert!(!buffer.committed());
    }

    #[test]
    fn has_terminal_sse_marker() {
        for terminal in [
            b"data: [DONE]\n\n".as_slice(),
            b"event: message_stop\ndata: {}\n\n",
            b"data: {\"type\":\"response.completed\"}\n\n",
            b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n",
        ] {
            assert!(has_terminal_marker(terminal));
        }
        assert!(!has_terminal_marker(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n"
        ));
    }

    #[test]
    fn is_retryable_stream_error() {
        assert!(retryable_read_error("unexpected EOF"));
        assert!(retryable_read_error("connection reset by peer"));
        assert!(retryable_read_error("deadline exceeded"));
        assert!(!retryable_read_error("operation canceled"));
        assert!(!retryable_read_error("invalid response status"));
    }

    #[tokio::test]
    async fn recoverable_stream_gives_up_after_budget() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let attempts = Arc::new(AtomicUsize::new(0));
        let route_attempts = attempts.clone();
        let app = axum::Router::new().fallback(axum::routing::any(move || {
            route_attempts.fetch_add(1, Ordering::SeqCst);
            async { axum::http::Response::new(axum::body::Body::empty()) }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        let url = format!("http://{address}/");
        let response = client.get(&url).send().await.unwrap();
        let initial = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|error| error.to_string()));
        let mut stream = recover_stream(initial, Some(client.get(&url)));
        assert!(stream.next().await.is_none());
        assert_eq!(attempts.load(Ordering::SeqCst), MAX_EARLY_RETRIES + 1);
        server.abort();
    }

    #[test]
    fn holds_then_commits_without_changing_bytes() {
        let mut buffer = HoldbackBuffer::new();
        assert_eq!(buffer.push(b"first"), None);
        assert_eq!(buffer.flush(), b"first");
        assert!(buffer.committed());
        assert_eq!(buffer.push(b"next"), Some(b"next".to_vec()));
    }
}
