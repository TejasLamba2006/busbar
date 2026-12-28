use std::io::Cursor;

use busbar_providers::errors::EventStreamReader;

use crate::support::eventstream_frame;

// go: internal/handlers/chat/kiro_handler_test.go::TestEventStreamReader_ReadFrame
#[test]
fn eventstream_reader_returns_event_header_and_payload() {
    let payload = br#"{"content":"test"}"#;
    let frame = eventstream_frame(&[(":event-type", "assistantResponseEvent")], payload);
    let parsed = EventStreamReader::new(Cursor::new(frame))
        .read_frame()
        .expect("valid frame")
        .expect("frame exists");
    assert_eq!(parsed.headers[":event-type"], "assistantResponseEvent");
    assert_eq!(parsed.payload, payload);
}
