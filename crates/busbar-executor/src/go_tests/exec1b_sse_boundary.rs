//! Go `internal/proxy/sse_frame_boundary_test.go` boundary and short-write contracts.

use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio_util::sync::CancellationToken;

use crate::sse_heartbeat::{HeartbeatLane, HeartbeatWriter};

#[derive(Clone)]
struct ShortWriter {
    accepted: usize,
    short: bool,
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl ShortWriter {
    fn new(accepted: usize) -> Self {
        Self {
            accepted,
            short: false,
            bytes: Arc::default(),
        }
    }

    fn short(accepted: usize) -> Self {
        Self {
            accepted,
            short: true,
            bytes: Arc::default(),
        }
    }

    fn text(&self) -> String {
        String::from_utf8(self.bytes.lock().unwrap().clone()).unwrap()
    }
}

impl Write for ShortWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(self.accepted);
        self.bytes.lock().unwrap().extend_from_slice(&bytes[..n]);
        if self.short { Ok(n) } else { Ok(bytes.len()) }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn writer<W: Write + Send + 'static>(target: W) -> HeartbeatWriter<W> {
    HeartbeatWriter::new(
        target,
        Duration::from_millis(3),
        HeartbeatLane::Comment,
        CancellationToken::new(),
    )
}

async fn idle() {
    tokio::time::sleep(Duration::from_millis(20)).await;
}

// go: internal/proxy/sse_frame_boundary_test.go::TestHeartbeatWriterCROnlyDefersWithoutInjecting
#[tokio::test]
async fn heartbeat_cr_only_defers_without_injecting() {
    let output = ShortWriter::new(usize::MAX);
    let heartbeat = writer(output.clone());
    let frame = b"event: message\rdata: {\"delta\":\"hi\"}\r\r";
    assert_eq!(heartbeat.write(frame).unwrap(), frame.len());
    idle().await;
    assert_eq!(output.text().as_bytes(), frame);

    let next = b"event: message\rdata: {\"delta\":\"next\"}\r\r";
    heartbeat.write(next).unwrap();
    assert!(
        output
            .text()
            .as_bytes()
            .starts_with(&[frame.as_slice(), next].concat())
    );
    heartbeat.close();
}

// go: internal/proxy/sse_frame_boundary_test.go::TestHeartbeatWriterCRLFBlankSplitAcrossWrites
#[tokio::test]
async fn heartbeat_crlf_blank_split_across_writes() {
    let output = ShortWriter::new(usize::MAX);
    let heartbeat = writer(output.clone());
    let head = b"event: message\r\ndata: {\"delta\":\"hi\"}\r\n";
    heartbeat.write(head).unwrap();
    idle().await;
    assert_eq!(output.text().as_bytes(), head);
    heartbeat.write(b"\r").unwrap();
    idle().await;
    assert_eq!(output.text().as_bytes(), [head.as_slice(), b"\r"].concat());
    heartbeat.write(b"\n").unwrap();
    assert!(
        output
            .text()
            .as_bytes()
            .starts_with(&[head.as_slice(), b"\r\n"].concat())
    );
    heartbeat.close();
}

// go: internal/proxy/sse_frame_boundary_test.go::TestHeartbeatWriterShortWriteScansAcceptedPrefixOnly
#[tokio::test]
async fn heartbeat_short_write_scans_accepted_prefix_only() {
    let frame = b"event: message\ndata: {\"delta\":\"hi\"}\n\n";
    let output = ShortWriter::short(20);
    let heartbeat = writer(output.clone());
    assert_eq!(heartbeat.write(frame).unwrap(), 20);
    assert_eq!(output.text().as_bytes(), &frame[..20]);
    idle().await;
    assert_eq!(output.text().as_bytes(), &frame[..20]);
    heartbeat.close();

    let output = ShortWriter::new(frame.len());
    let heartbeat = writer(output.clone());
    assert_eq!(heartbeat.write(frame).unwrap(), frame.len());
    assert_eq!(output.text().as_bytes(), frame);
    idle().await;
    assert!(output.text().as_bytes().starts_with(frame));
    heartbeat.close();

    let output = ShortWriter::short(0);
    let heartbeat = writer(output.clone());
    assert_eq!(heartbeat.write(b"event: message\ndata: {}\n\n").unwrap(), 0);
    assert!(output.text().is_empty());
    heartbeat.close();
}

// go: internal/proxy/sse_frame_boundary_test.go::TestHeartbeatWriterDoesNotInjectInsideSSEFrame
#[tokio::test]
async fn heartbeat_does_not_inject_inside_sse_frame() {
    for newline in [b"\n".as_slice(), b"\r\n".as_slice()] {
        let output = ShortWriter::new(usize::MAX);
        let heartbeat = writer(output.clone());
        let frame = [
            b"event: message".as_slice(),
            newline,
            b"data: {\"delta\":\"hi\"}".as_slice(),
            newline,
            newline,
        ]
        .concat();
        let cut = frame
            .windows(newline.len() * 2)
            .position(|pair| pair == [newline, newline].concat())
            .unwrap()
            + newline.len();
        let (first, second) = frame.split_at(cut);
        heartbeat.write(first).unwrap();
        idle().await;
        assert_eq!(output.text().as_bytes(), first);
        heartbeat.write(second).unwrap();
        assert!(output.text().as_bytes().starts_with(&frame));
        heartbeat.close();
    }
}
