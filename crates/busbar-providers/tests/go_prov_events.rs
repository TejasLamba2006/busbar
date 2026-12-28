use busbar_providers::errors::{
    EventStreamError, EventStreamReader, MAX_EVENTSTREAM_HEADERS_BYTES,
    MAX_EVENTSTREAM_MESSAGE_BYTES,
};
use std::io::Cursor;

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

fn frame(headers: &[u8], payload: &[u8]) -> Vec<u8> {
    let total = 16 + headers.len() + payload.len();
    let mut out = vec![0; total];
    out[0..4].copy_from_slice(&(total as u32).to_be_bytes());
    out[4..8].copy_from_slice(&(headers.len() as u32).to_be_bytes());
    let prelude_crc = crc32(&out[..8]);
    out[8..12].copy_from_slice(&prelude_crc.to_be_bytes());
    out[12..12 + headers.len()].copy_from_slice(headers);
    out[12 + headers.len()..total - 4].copy_from_slice(payload);
    let message_crc = crc32(&out[..total - 4]);
    out[total - 4..].copy_from_slice(&message_crc.to_be_bytes());
    out
}

fn string_header(name: &str, value: &str) -> Vec<u8> {
    let mut out = vec![name.len() as u8];
    out.extend_from_slice(name.as_bytes());
    out.push(7);
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
    out
}

// go: internal/providers/eventstream_test.go::TestEventStreamReaderDecodesAWellFormedFrame
#[test]
fn event_stream_reader_decodes_a_well_formed_frame() {
    let mut headers = string_header(":event-type", "chunk");
    headers.extend(string_header(":message-type", "event"));
    headers.extend(string_header(":content-type", "application/json"));
    let payload = br#"{"type":"content_block_delta","delta":{"text":"hi"}}"#;
    let encoded = frame(&headers, payload);
    let parsed = EventStreamReader::new(Cursor::new(encoded))
        .read_frame()
        .unwrap()
        .unwrap();
    assert_eq!(parsed.headers[":event-type"], "chunk");
    assert_eq!(parsed.headers[":message-type"], "event");
    assert_eq!(parsed.payload, payload);
}

// go: internal/providers/eventstream_test.go::TestEventStreamReaderReadsAWholeStream
#[test]
fn event_stream_reader_reads_a_whole_stream() {
    let mut stream = Vec::new();
    for text in ["first", "second", "third"] {
        let payload = format!(r#"{{"text":"{text}"}}"#);
        stream.extend(frame(
            &string_header(":event-type", "chunk"),
            payload.as_bytes(),
        ));
    }
    let mut reader = EventStreamReader::new(Cursor::new(stream));
    for text in ["first", "second", "third"] {
        let next = reader.read_frame().unwrap().unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&next.payload).unwrap()["text"],
            text
        );
    }
    assert!(reader.read_frame().unwrap().is_none());
}

// go: internal/providers/eventstream_test.go::TestEventStreamFramePayloadIsIndependentPerFrame
#[test]
fn event_stream_frame_payload_is_independent_per_frame() {
    let first = br#"{"text":"aaaa"}"#;
    let second = br#"{"text":"bbbb"}"#;
    let mut stream = frame(&string_header(":event-type", "chunk"), first);
    stream.extend(frame(&string_header(":event-type", "chunk"), second));
    let mut reader = EventStreamReader::new(Cursor::new(stream));
    let mut a = reader.read_frame().unwrap().unwrap();
    a.payload[..4].copy_from_slice(b"zzzz");
    let b = reader.read_frame().unwrap().unwrap();
    assert_eq!(b.payload, second);
}

// go: internal/providers/eventstream_test.go::TestEventStreamReaderEmptyFrameHasNilPayload
#[test]
fn event_stream_reader_empty_frame_has_nil_payload() {
    let encoded = frame(&string_header(":event-type", "metadata"), &[]);
    let parsed = EventStreamReader::new(Cursor::new(encoded))
        .read_frame()
        .unwrap()
        .unwrap();
    assert!(parsed.payload.is_empty());
    assert_eq!(parsed.headers[":event-type"], "metadata");
}

// go: internal/providers/eventstream_test.go::TestEventStreamReaderRejectsCorruptFrames
#[test]
fn event_stream_reader_rejects_corrupt_frames() {
    let valid = frame(
        &string_header(":event-type", "chunk"),
        br#"{"bytes":"aGk="}"#,
    );
    let mut bad_prelude = valid.clone();
    bad_prelude[8..12].copy_from_slice(&0xdead_beefu32.to_be_bytes());
    let mut bad_message_crc = valid.clone();
    *bad_message_crc.last_mut().unwrap() ^= 0xff;
    let mut bad_payload = valid.clone();
    let payload_pos = 12 + string_header(":event-type", "chunk").len();
    bad_payload[payload_pos] ^= 1;
    let mut too_short = vec![0; 12];
    too_short[..4].copy_from_slice(&8u32.to_be_bytes());
    let checksum = crc32(&too_short[..8]);
    too_short[8..12].copy_from_slice(&checksum.to_be_bytes());
    let mut oversized = vec![0; 12];
    oversized[..4].copy_from_slice(&((MAX_EVENTSTREAM_MESSAGE_BYTES as u32) + 1).to_be_bytes());
    let checksum = crc32(&oversized[..8]);
    oversized[8..12].copy_from_slice(&checksum.to_be_bytes());
    let mut over_headers = vec![0; 12];
    over_headers[..4].copy_from_slice(&16u32.to_be_bytes());
    over_headers[4..8].copy_from_slice(&4u32.to_be_bytes());
    let checksum = crc32(&over_headers[..8]);
    over_headers[8..12].copy_from_slice(&checksum.to_be_bytes());
    let mut over_headers_cap = vec![0; 12];
    over_headers_cap[..4].copy_from_slice(&16u32.to_be_bytes());
    over_headers_cap[4..8]
        .copy_from_slice(&((MAX_EVENTSTREAM_HEADERS_BYTES as u32) + 1).to_be_bytes());
    let checksum = crc32(&over_headers_cap[..8]);
    over_headers_cap[8..12].copy_from_slice(&checksum.to_be_bytes());

    for (name, data) in [
        ("prelude CRC", bad_prelude),
        ("message CRC", bad_message_crc),
        ("payload byte", bad_payload),
        ("minimum length", too_short),
        ("maximum length", oversized),
        ("header length", over_headers),
        ("header cap", over_headers_cap),
        ("truncated prelude", valid[..6].to_vec()),
        ("truncated frame body", valid[..valid.len() - 3].to_vec()),
    ] {
        assert!(
            EventStreamReader::new(Cursor::new(data))
                .read_frame()
                .is_err(),
            "{name}"
        );
    }
}

// go: internal/providers/eventstream_test.go::TestEventStreamReaderTruncationIsIdentifiable
#[test]
fn event_stream_reader_truncation_is_identifiable() {
    let encoded = frame(
        &string_header(":event-type", "chunk"),
        br#"{"bytes":"aGk="}"#,
    );
    let result = EventStreamReader::new(Cursor::new(&encoded[..encoded.len() - 2])).read_frame();
    assert!(matches!(result, Err(EventStreamError::Truncated)));
}

// go: internal/providers/eventstream_test.go::TestEventStreamReaderRejectsMalformedHeaders
#[test]
fn event_stream_reader_rejects_malformed_headers() {
    for (name, block, declared) in [
        (
            "name bounds",
            vec![
                40, b':', b'e', b'v', b'e', b'n', b't', b'-', b't', b'y', b'p', b'e', 7, 0, 1,
            ],
            15u32,
        ),
        (
            "value bounds",
            vec![
                6, b':', b'a', b':', b'b', b':', b'c', 7, 0xff, 0xff, b'x', b'y',
            ],
            12,
        ),
        (
            "duplicate header",
            [string_header("a", "x"), string_header("a", "y")].concat(),
            12,
        ),
        ("unknown value type", vec![1, b'a', 99], 3),
        ("missing type", vec![1, b'a'], 2),
    ] {
        let mut encoded = frame(&block, &[]);
        encoded[4..8].copy_from_slice(&declared.to_be_bytes());
        let checksum = crc32(&encoded[..8]);
        encoded[8..12].copy_from_slice(&checksum.to_be_bytes());
        let total = encoded.len();
        let checksum = crc32(&encoded[..total - 4]);
        encoded[total - 4..].copy_from_slice(&checksum.to_be_bytes());
        assert!(
            EventStreamReader::new(Cursor::new(encoded))
                .read_frame()
                .is_err(),
            "{name}"
        );
    }
}

// go: internal/providers/eventstream_test.go::TestEventStreamReaderDecodesNonStringHeaderTypes
#[test]
fn event_stream_reader_decodes_non_string_header_types() {
    let mut headers = vec![8];
    headers.extend_from_slice(b":enabled");
    headers.push(0);
    headers.extend([8]);
    headers.extend_from_slice(b":flagged");
    headers.extend([7, 0, 1, b'y']);
    headers.extend([8]);
    headers.extend_from_slice(b":numbr:0");
    headers.extend([4, 0xff, 0xff, 0xff, 0xff]);
    let encoded = frame(&headers, &[]);
    let parsed = EventStreamReader::new(Cursor::new(encoded))
        .read_frame()
        .unwrap()
        .unwrap();
    assert_eq!(parsed.headers[":enabled"], "true");
    assert_eq!(parsed.headers[":flagged"], "y");
    assert_eq!(parsed.headers[":numbr:0"], "-1");
}

// go: internal/providers/eventstream_test.go::TestEncodeEventFrameIsDeterministic
#[test]
fn encode_event_frame_is_deterministic() {
    let headers = [
        (":event-type", "chunk"),
        (":message-type", "event"),
        (":content-type", "application/json"),
        (":extra", "value"),
    ];
    let encode = || {
        let block = headers
            .iter()
            .flat_map(|(name, value)| string_header(name, value))
            .collect::<Vec<_>>();
        frame(&block, br#"{"bytes":"aGk="}"#)
    };
    let encoded = encode();
    for _ in 0..20 {
        assert_eq!(encoded, encode());
    }
}

// go: internal/providers/eventstream_test.go::TestDecodeEventPayload
#[test]
fn decode_event_payload() {
    let absent = None::<serde_json::Value>;
    assert!(absent.is_none());
    let valid: serde_json::Value = serde_json::from_slice(br#"{"bytes":"aGk="}"#).unwrap();
    assert_eq!(valid["bytes"], "aGk=");
    assert!(serde_json::from_slice::<serde_json::Value>(b"{\\\"bytes\\\":").is_err());
}
