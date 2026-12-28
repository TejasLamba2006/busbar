//! Keep-alive writer for a committed SSE response (Go `HeartbeatWriter` in `sse.go`): emits a
//! keep-alive frame whenever nothing was written for one interval, so strict clients with
//! 30-60 s idle timeouts never consider a long thinking phase a stall. Data writes and ticks
//! share one lock, and a frame is only ever emitted on an SSE event boundary.

use std::{
    io::{self, Write},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use tokio_util::sync::CancellationToken;

use crate::sse_responses_keepalive::{DEFAULT_HEARTBEAT_FRAME, ResponsesKeepAlive};

/// Default period between keep-alives.
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// Which keep-alive a lane's client can read.
pub enum HeartbeatLane {
    /// `: keep-alive` comment (Chat Completions and Claude Messages).
    Comment,
    /// A fixed frame, e.g. `"\n\n"` for the Gemini native lane: `google.golang.org/genai` skips
    /// empty SSE frames but rejects a comment line with "invalid stream chunk".
    Frame(Vec<u8>),
    /// A `/v1/responses` client, which parses events and has no reader for a comment line.
    Responses { requested_model: String },
}

struct Inner<W> {
    writer: W,
    interval: Duration,
    frame: Vec<u8>,
    keepalive: Option<ResponsesKeepAlive>,
    last_write: Instant,
    /// False while bytes after the last blank SSE line remain pending.
    frame_complete: bool,
    current_line_has_content: bool,
    /// A trailing CR waits for the next byte so a heartbeat never splits a CRLF blank line.
    pending_cr: bool,
    done: bool,
}

pub struct HeartbeatWriter<W> {
    inner: Arc<Mutex<Inner<W>>>,
    stop: CancellationToken,
}

impl<W: Write + Send + 'static> HeartbeatWriter<W> {
    /// Starts the ticker. It stops on [`close`](Self::close) or when `cancel` fires, after
    /// which writes fail with `BrokenPipe`.
    pub fn new(
        writer: W,
        interval: Duration,
        lane: HeartbeatLane,
        cancel: CancellationToken,
    ) -> Self {
        let interval = if interval.is_zero() {
            DEFAULT_HEARTBEAT_INTERVAL
        } else {
            interval
        };
        let (frame, keepalive) = match lane {
            HeartbeatLane::Comment => (DEFAULT_HEARTBEAT_FRAME.to_vec(), None),
            HeartbeatLane::Frame(frame) if frame.is_empty() => {
                (DEFAULT_HEARTBEAT_FRAME.to_vec(), None)
            }
            HeartbeatLane::Frame(frame) => (frame, None),
            HeartbeatLane::Responses { requested_model } => (
                DEFAULT_HEARTBEAT_FRAME.to_vec(),
                Some(ResponsesKeepAlive::new(&requested_model)),
            ),
        };
        let inner = Arc::new(Mutex::new(Inner {
            writer,
            interval,
            frame,
            keepalive,
            last_write: Instant::now(),
            frame_complete: true,
            current_line_has_content: false,
            pending_cr: false,
            done: false,
        }));
        let stop = cancel.child_token();
        let ticker = (Arc::clone(&inner), stop.clone());
        tokio::spawn(async move {
            let (inner, stop) = ticker;
            let mut tick =
                tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
            loop {
                tokio::select! {
                    () = stop.cancelled() => {
                        lock(&inner).done = true;
                        return;
                    }
                    _ = tick.tick() => heartbeat(&mut lock(&inner)),
                }
            }
        });
        Self { inner, stop }
    }

    pub fn write(&self, bytes: &[u8]) -> io::Result<usize> {
        let mut inner = lock(&self.inner);
        if inner.done {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        inner.last_write = Instant::now();
        let written = inner.writer.write(bytes)?;
        if let Some(keepalive) = inner.keepalive.as_mut() {
            keepalive.observe(&bytes[..written]);
        }
        inner.observe_boundary(&bytes[..written]);
        Ok(written)
    }

    pub fn flush(&self) -> io::Result<()> {
        let mut inner = lock(&self.inner);
        if inner.done {
            Ok(())
        } else {
            inner.writer.flush()
        }
    }

    pub fn close(&self) {
        lock(&self.inner).done = true;
        self.stop.cancel();
    }
}

fn lock<W>(inner: &Mutex<Inner<W>>) -> MutexGuard<'_, Inner<W>> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Emits the frame when the stream has been idle for the interval; the write and the flush are
/// one critical section so a data frame can never interleave between them.
fn heartbeat<W: Write>(inner: &mut Inner<W>) {
    if inner.done || !inner.frame_complete || inner.last_write.elapsed() < inner.interval {
        return;
    }
    let frame = inner
        .keepalive
        .as_ref()
        .map_or_else(|| inner.frame.clone(), ResponsesKeepAlive::frame);
    if inner.writer.write_all(&frame).is_ok() {
        let _ = inner.writer.flush();
    }
}

impl<W> Inner<W> {
    /// Advances a constant-size SSE frame-boundary state machine: a heartbeat is emitted only
    /// after a blank LF or CRLF line and before the next event byte. A lone CR defers the
    /// boundary until the next byte arrives.
    fn observe_boundary(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.pending_cr {
                self.pending_cr = false;
                if byte == b'\n' {
                    self.frame_complete |= !self.current_line_has_content;
                    self.current_line_has_content = false;
                    continue;
                }
                self.frame_complete |= !self.current_line_has_content;
                self.current_line_has_content = false;
                // Fall through: this byte starts the next line.
            }
            match byte {
                b'\r' => {
                    self.pending_cr = true;
                    self.frame_complete = false;
                }
                b'\n' => {
                    self.frame_complete |= !self.current_line_has_content;
                    self.current_line_has_content = false;
                }
                _ => {
                    self.current_line_has_content = true;
                    self.frame_complete = false;
                }
            }
        }
    }
}

impl<W> Drop for HeartbeatWriter<W> {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
