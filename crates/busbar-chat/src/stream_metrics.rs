//! Timing and capped content capture for a proxied stream.

use std::time::Instant;

use parking_lot::Mutex;

/// Maximum response content retained for token estimation; a huge upstream
/// response must not balloon per-request memory just to estimate tokens.
pub const RESPONSE_CAPTURE_MAX: usize = 100_000;

/// Size-capped buffer keeping only the first `RESPONSE_CAPTURE_MAX` bytes.
#[derive(Debug, Default)]
pub struct ResponseBuf {
    buf: Vec<u8>,
    done: bool,
}

impl ResponseBuf {
    pub fn write(&mut self, chunk: &[u8]) {
        if self.done {
            return;
        }
        let room = RESPONSE_CAPTURE_MAX - self.buf.len();
        if chunk.len() >= room {
            self.buf.extend_from_slice(&chunk[..room]);
            self.done = true;
        } else {
            self.buf.extend_from_slice(chunk);
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn reset(&mut self) {
        self.buf = Vec::new();
        self.done = false;
    }
}

#[derive(Debug, Default)]
struct Timing {
    first_token: Option<Instant>,
    last_token: Option<Instant>,
    max_gap_ms: i64,
}

/// Output-rate metrics of a streamed turn: first/last chunk, the widest gap
/// between two chunks, and tokens per second over the streamed span.
#[derive(Debug, Default)]
pub struct StreamMetrics {
    pub output_tokens: usize,
    timing: Mutex<Timing>,
}

impl StreamMetrics {
    /// Records one chunk arriving at `now`.
    pub fn note_output(&self, now: Instant) {
        let mut timing = self.timing.lock();
        match (timing.first_token, timing.last_token) {
            (Some(_), Some(last)) => {
                let gap = now.saturating_duration_since(last).as_millis() as i64;
                timing.max_gap_ms = timing.max_gap_ms.max(gap);
            }
            _ => timing.first_token = Some(now),
        }
        timing.last_token = Some(now);
    }

    pub fn max_gap_ms(&self) -> i64 {
        self.timing.lock().max_gap_ms
    }

    /// Milliseconds from the first streamed chunk to the last; 0 when none streamed.
    pub fn elapsed_ms(&self) -> i64 {
        elapsed_ms(&self.timing.lock())
    }

    /// Output tokens per second of streamed generation; 0 with no tokens or no elapsed time.
    pub fn tok_per_sec(&self) -> f64 {
        if self.output_tokens == 0 {
            return 0.0;
        }
        match elapsed_ms(&self.timing.lock()) {
            elapsed if elapsed > 0 => self.output_tokens as f64 / (elapsed as f64 / 1000.0),
            _ => 0.0,
        }
    }
}

fn elapsed_ms(timing: &Timing) -> i64 {
    match (timing.first_token, timing.last_token) {
        (Some(first), Some(last)) => last.saturating_duration_since(first).as_millis() as i64,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    // go: internal/handlers/shared/types_test.go::TestStreamMetrics_TokPerSec
    #[test]
    fn stream_metrics_tok_per_sec() {
        let now = Instant::now();
        let mut metrics = StreamMetrics::default();
        assert_eq!(
            (
                metrics.tok_per_sec(),
                metrics.elapsed_ms(),
                metrics.output_tokens
            ),
            (0.0, 0, 0)
        );

        metrics.output_tokens = 3;
        metrics.note_output(now);
        metrics.note_output(now);
        assert_eq!(metrics.elapsed_ms(), 0);
        assert_eq!(metrics.tok_per_sec(), 0.0);

        metrics.output_tokens = 10;
        let one_sec = now + Duration::from_secs(1);
        metrics.note_output(one_sec);
        assert_eq!(metrics.elapsed_ms(), 1000);
        assert_eq!(metrics.max_gap_ms(), 1000);
        assert_eq!(metrics.tok_per_sec(), 10.0);

        metrics.output_tokens = 20;
        metrics.note_output(one_sec + Duration::from_secs(2));
        assert_eq!(metrics.max_gap_ms(), 2000);
        let rate = metrics.tok_per_sec();
        assert!((6.6..6.8).contains(&rate), "tokPerSec={rate}, want ~6.67");
    }

    // go: internal/handlers/shared/types_test.go::TestStreamMetrics_NilReceiver
    #[test]
    fn stream_metrics_without_output_reports_zero() {
        // Go's nil receiver maps to metrics that never saw a chunk.
        let metrics = StreamMetrics::default();
        assert_eq!(metrics.tok_per_sec(), 0.0);
        assert_eq!(metrics.elapsed_ms(), 0);
        assert_eq!(metrics.max_gap_ms(), 0);
    }

    #[test]
    fn response_buf_keeps_only_the_first_cap_bytes() {
        let mut buf = ResponseBuf::default();
        buf.write(&vec![b'a'; RESPONSE_CAPTURE_MAX - 1]);
        buf.write(b"bcd");
        buf.write(b"ignored");
        assert_eq!(buf.len(), RESPONSE_CAPTURE_MAX);
        assert_eq!(buf.as_bytes().last(), Some(&b'b'));
        buf.reset();
        assert!(buf.is_empty());
        buf.write(b"x");
        assert_eq!(buf.as_bytes(), b"x");
    }
}
