//! What the pre-pivot direct routes exist to preserve, asserted through production symbols.

use std::io::Cursor;

use busbar_providers::errors::EventStreamReader;
use busbar_translator::claude::translate_claude_to_openai_request;
use busbar_translator::shared::schema::clean_parameters_schema;
use serde_json::{Value, json};

use crate::support::eventstream_frame;

/// A Claude Messages request carrying every property the direct routes exist to preserve: an
/// is_error tool result, an inline image in that result, a signed thinking block, and a tool
/// schema with `$ref`.
fn claude_fixture() -> Value {
    json!({
        "model": "claude-3-7-sonnet",
        "system": "You are a helpful coding assistant.",
        "thinking": {"type": "enabled", "budget_tokens": 10000},
        "messages": [
            {"role": "user", "content": "Run calculation"},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "Calculating 1/0 which triggers division by zero.", "signature": "sig_thought_9router_123"},
                {"type": "tool_use", "id": "toolu_calc_01", "name": "divide", "input": {"dividend": 1, "divisor": 0}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_calc_01", "is_error": true, "content": [
                    {"type": "text", "text": "division by zero error"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png",
                        "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}}
                ]}
            ]}
        ],
        "tools": [{
            "name": "divide",
            "description": "Divide two numbers",
            "input_schema": {
                "type": "object",
                "properties": {"dividend": {"type": "number"}, "divisor": {"type": "number"}},
                "required": ["dividend", "divisor"],
                "$ref": "#/definitions/DivisionParams",
                "definitions": {"DivisionParams": {"type": "object"}}
            }
        }]
    })
}

// go: internal/handlers/chat/direct_routes_dispatch_test.go::TestDirectRoutes_PivotLosesToolErrorState
#[test]
fn pivot_loses_tool_error_state() {
    let openai = translate_claude_to_openai_request(&claude_fixture());
    let messages = openai["messages"].as_array().expect("messages");
    let tool = messages
        .iter()
        .find(|message| message["role"] == "tool")
        .unwrap_or_else(|| panic!("the pivot produced no role=tool message:\n{openai}"));
    assert_eq!(
        tool["tool_call_id"], "toolu_calc_01",
        "the pivot changed the id it must at least carry"
    );
    assert!(
        tool.get("is_error").is_none(),
        "the pivot now preserves is_error; the direct Responses route no longer has that gap to close:\n{openai}"
    );
    // The Chat lane has one reasoning_content string and no field for a signature.
    assert!(
        !openai.to_string().contains("sig_thought_9router_123"),
        "the pivot now preserves the thought signature:\n{openai}"
    );
}

// go: internal/handlers/chat/direct_routes_dispatch_test.go::TestDirectRoutes_GeminiSchemaSanitization
#[test]
fn gemini_schema_sanitization() {
    let raw = json!({
        "type": "object",
        "properties": {"dividend": {"type": "number"}, "divisor": {"type": "number"}},
        "required": ["dividend", "divisor"],
        "$ref": "#/definitions/DivisionParams",
        "definitions": {"DivisionParams": {"type": "object"}}
    });
    let cleaned = clean_parameters_schema(&raw);
    assert!(cleaned.get("$ref").is_none(), "$ref survived:\n{cleaned}");
    assert!(
        cleaned.get("definitions").is_none(),
        "definitions survived:\n{cleaned}"
    );
    assert!(
        cleaned.get("properties").is_some(),
        "the schema that was meant to be kept is gone:\n{cleaned}"
    );
}

// go: internal/handlers/chat/direct_routes_dispatch_test.go::TestDirectRoutes_KiroEventStreamDecoding
#[test]
fn kiro_event_stream_decoding() {
    let payload = br#"{"assistantResponseEvent":{"content":"Hello from Kiro"}}"#;
    let frame = eventstream_frame(
        &[(":event-type", "assistantResponseEvent"), (":message-type", "event")],
        payload,
    );
    let got = EventStreamReader::new(Cursor::new(frame.clone()))
        .read_frame()
        .expect("ReadFrame on a well-formed frame")
        .expect("a frame");
    assert_eq!(got.payload, payload);
    assert_eq!(got.headers[":event-type"], "assistantResponseEvent");

    // A single flipped payload byte must be rejected by the message CRC.
    let mut corrupt = frame;
    let at = corrupt.len() - 5;
    corrupt[at] ^= 0xff;
    assert!(
        EventStreamReader::new(Cursor::new(corrupt)).read_frame().is_err(),
        "ReadFrame accepted a frame with a broken message CRC"
    );
}

// go: internal/handlers/chat/direct_routes_dispatch_test.go::TestDirectRoutes_ComboLeavesShareAnImmutableBody
#[test]
fn combo_leaves_share_an_immutable_body() {
    let raw = claude_fixture();
    let pristine = raw.clone();
    for _target in ["chat-pivot", "chat-pivot"] {
        let _ = translate_claude_to_openai_request(&raw);
        assert_eq!(
            raw, pristine,
            "a converter mutated the client body; the next combo leaf would receive a converted payload"
        );
    }
}
