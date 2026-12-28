//! The outbound tap on a streamed reply (Go `guardrailTap` and `guardrailStreamOutcome`).

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::Stream;
use busbar_executor::ByteStream;
use busbar_policy::guardrails::{Outbound, ResponseSink};
use parking_lot::Mutex;

/// Collects what the tap releases so the stream can hand it to the client.
#[derive(Clone, Default)]
pub(super) struct Released(Arc<Mutex<Vec<u8>>>);

impl ResponseSink for Released {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.lock().extend_from_slice(bytes);
        Ok(())
    }

    // The head is always spent for a stream (see `Guarded::new`), so a block ends the turn
    // inside the stream and this is never reached.
    fn error(&mut self, status: u16, message: &str) {
        let frame = format!("data: {{\"error\":{{\"message\":\"{message}\",\"code\":{status}}}}}\n\n");
        self.0.lock().extend_from_slice(frame.as_bytes());
    }
}

/// The failure a cut stream reports to the usage log: the transport succeeded, but billing the
/// turn as served would credit content nobody received. A 451 is never retried or failed over.
pub(super) fn blocked_error() -> busbar_core::Error {
    busbar_core::Error::Upstream {
        status: 451,
        body: super::blocked_body(),
    }
}

pub(super) struct Guarded {
    inner: Option<ByteStream>,
    tap: Outbound<Released>,
    released: Released,
    failure: Option<busbar_core::Error>,
}

impl Guarded {
    pub(super) fn new(inner: ByteStream, mut tap: Outbound<Released>, released: Released) -> Self {
        // The response head went out before the first frame, so a block cannot become a status.
        tap.write_header();
        Self {
            inner: Some(inner),
            tap,
            released,
            failure: None,
        }
    }

    /// Release what is held, end the turn, and remember how it ended.
    fn finish(&mut self, upstream: Option<busbar_core::Error>) {
        self.tap.close();
        self.inner = None;
        self.failure = if self.tap.blocked() {
            Some(blocked_error())
        } else {
            upstream
        };
    }
}

impl Stream for Guarded {
    type Item = busbar_core::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            {
                let mut out = this.released.0.lock();
                if !out.is_empty() {
                    return Poll::Ready(Some(Ok(Bytes::from(std::mem::take(&mut *out)))));
                }
            }
            if let Some(error) = this.failure.take() {
                return Poll::Ready(Some(Err(error)));
            }
            let Some(inner) = this.inner.as_mut() else {
                return Poll::Ready(None);
            };
            match inner.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => {
                    // The sink cannot fail.
                    let _ = this.tap.write(&chunk);
                    // Nothing after a block reaches the client, so the upstream is let go.
                    if this.tap.blocked() {
                        this.finish(None);
                    }
                }
                Poll::Ready(Some(Err(error))) => this.finish(Some(error)),
                Poll::Ready(None) => this.finish(None),
            }
        }
    }
}
