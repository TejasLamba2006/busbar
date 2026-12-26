//! Incremental Server-Sent-Events codec shared by translators and executors.

use bytes::{Bytes, BytesMut};

/// One parsed SSE event. `data` joins multiple `data:` lines with `\n`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
}

impl SseEvent {
    pub fn data(data: impl Into<String>) -> Self {
        SseEvent {
            event: None,
            data: data.into(),
            id: None,
        }
    }
    pub fn named(event: impl Into<String>, data: impl Into<String>) -> Self {
        SseEvent {
            event: Some(event.into()),
            data: data.into(),
            id: None,
        }
    }
    pub fn is_done(&self) -> bool {
        self.data.trim() == "[DONE]"
    }
    /// Wire encoding, including the blank-line terminator.
    pub fn encode(&self) -> Bytes {
        let mut out = String::with_capacity(self.data.len() + 32);
        if let Some(e) = &self.event {
            out.push_str("event: ");
            out.push_str(e);
            out.push('\n');
        }
        if let Some(i) = &self.id {
            out.push_str("id: ");
            out.push_str(i);
            out.push('\n');
        }
        for line in self.data.split('\n') {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
        Bytes::from(out)
    }
}

/// Feed arbitrary byte chunks, get complete events back. Handles `\n`, `\r\n`
/// and `\r` line endings, comments (`:`) and chunk boundaries mid-line.
#[derive(Debug, Default)]
pub struct SseParser {
    buf: BytesMut,
    cur: SseEvent,
    has_data: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n' || b == b'\r') {
            // A trailing '\r' might be the first half of "\r\n"; wait for more bytes.
            if self.buf[pos] == b'\r' && pos + 1 == self.buf.len() {
                break;
            }
            let line = self.buf.split_to(pos);
            let sep = self.buf[0];
            let _ = self
                .buf
                .split_to(if sep == b'\r' && self.buf.get(1) == Some(&b'\n') {
                    2
                } else {
                    1
                });
            self.line(&String::from_utf8_lossy(&line), &mut out);
        }
        out
    }

    /// Flush a final event that lacked the trailing blank line.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let line = self.buf.split();
            self.line(&String::from_utf8_lossy(&line), &mut out);
        }
        self.line("", &mut out);
        out
    }

    fn line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            if self.has_data || self.cur.event.is_some() {
                out.push(std::mem::take(&mut self.cur));
            }
            self.has_data = false;
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "data" => {
                if self.has_data {
                    self.cur.data.push('\n');
                }
                self.cur.data.push_str(value);
                self.has_data = true;
            }
            "event" => self.cur.event = Some(value.to_string()),
            "id" => self.cur.id = Some(value.to_string()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_across_chunk_boundaries_and_crlf() {
        let mut p = SseParser::new();
        let mut ev = p.push(b"event: message_start\r\ndata: {\"a\"");
        assert!(ev.is_empty());
        ev.extend(p.push(b":1}\r\n\r\ndata: [DONE]\n\n"));
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].event.as_deref(), Some("message_start"));
        assert_eq!(ev[0].data, "{\"a\":1}");
        assert!(ev[1].is_done());
    }

    #[test]
    fn multiline_data_and_finish() {
        let mut p = SseParser::new();
        assert!(p.push(b"data: a\ndata: b\n").is_empty());
        let ev = p.finish();
        assert_eq!(ev[0].data, "a\nb");
        assert_eq!(&ev[0].encode()[..], b"data: a\ndata: b\n\n");
    }
}
