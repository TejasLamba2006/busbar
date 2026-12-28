//! internal/proxy/executor/claude_decloak_test.go

use std::collections::HashMap;

use crate::claude_decloak::{
    ClaudeStreamDecloaker, DecloakedEvent, decloak_claude_response_body, extract_event_type,
};

fn join_events(events: &[DecloakedEvent]) -> String {
    events
        .iter()
        .map(|event| {
            let payload = String::from_utf8_lossy(&event.payload);
            if event.event_type.is_empty() {
                format!("data: {payload}\n\n")
            } else {
                format!("event: {}\ndata: {payload}\n\n", event.event_type)
            }
        })
        .collect()
}

fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
        .collect()
}

#[test]
fn stream_decloaker_bare_and_sse_forms() {
    // go: internal/proxy/executor/claude_decloak_test.go::TestClaudeStreamDecloaker_BareAndSSEForms
    let names = map(&[("bash_ide", "bash")]);
    let event = r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_x","name":"bash_ide"}}"#;

    let sse = join_events(
        &ClaudeStreamDecloaker::new(names.clone()).events(format!("data: {event}\n\n").as_bytes()),
    );
    assert!(
        sse.contains(r#""name":"bash""#) && !sse.contains("bash_ide"),
        "SSE form not decloaked: {sse}"
    );

    let bare = join_events(&ClaudeStreamDecloaker::new(names.clone()).events(event.as_bytes()));
    assert!(
        !bare.contains("data: data:"),
        "bare form must not gain a second data: prefix: {bare:?}"
    );
    assert!(
        bare.contains(r#""name":"bash""#) && !bare.contains("bash_ide"),
        "bare form not decloaked: {bare}"
    );

    let unknown = join_events(
        &ClaudeStreamDecloaker::new(names.clone()).events(br#"{"type":"content_block_start","content_block":{"type":"tool_use","name":"other_ide","id":"i"}}"#),
    );
    assert!(
        !unknown.contains("other_ide") && unknown.contains(r#""name":"other""#),
        "untracked cloaked name not recovered from its suffix: {unknown}"
    );

    let plain = join_events(
        &ClaudeStreamDecloaker::new(names).events(br#"{"type":"content_block_start","content_block":{"type":"tool_use","name":"not_ours","id":"i"}}"#),
    );
    assert!(
        plain.contains(r#""name":"not_ours""#),
        "a name with no suffix must pass through untouched: {plain}"
    );
}

#[test]
fn stream_decloaker_done_no_double_prefix() {
    // go: internal/proxy/executor/claude_decloak_test.go::TestClaudeStreamDecloaker_DoneNoDoublePrefix
    let events =
        ClaudeStreamDecloaker::new(map(&[("bash_ide", "bash")])).events(b"data: [DONE]\n\n");
    assert_eq!(events.len(), 1, "expected exactly one event");
    assert_eq!(events[0].payload, b"[DONE]", "expected bare [DONE]");
    assert!(
        !join_events(&events).contains("data: data:"),
        "double data: prefix on [DONE]"
    );
}

#[test]
fn extract_event_type_root_only() {
    // go: internal/proxy/executor/claude_decloak_test.go::TestExtractEventType_RootOnly
    assert_eq!(
        extract_event_type(
            r#"{"content_block":{"type":"tool_use","name":"Task"},"type":"content_block_start"}"#
        ),
        "content_block_start"
    );
    assert_eq!(
        extract_event_type(r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#),
        "message_delta"
    );
    assert_eq!(
        extract_event_type("not json"),
        "",
        "expected empty for non-JSON"
    );
}

#[test]
fn stream_decloaker_converts_decoy_stream() {
    // go: internal/proxy/executor/claude_decloak_test.go::TestClaudeStreamDecloaker_ConvertsDecoyStream
    let mut decloaker = ClaudeStreamDecloaker::new(map(&[("calc_ide", "calc")]));

    let events = decloaker.events(br#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"Task"}}"#);
    assert_eq!(
        events.len(),
        2,
        "expected converted start + synthetic text_delta"
    );
    assert!(
        String::from_utf8_lossy(&events[0].payload).contains(r#""type":"text""#),
        "expected decoy block start converted to text"
    );
    let delta = String::from_utf8_lossy(&events[1].payload);
    assert!(
        events[1].event_type == "content_block_delta"
            && delta.contains(r#""type":"text_delta""#)
            && delta.contains("[Tool Task is unavailable]"),
        "expected synthetic text_delta with notice: {delta}"
    );

    let suppressed = decloaker.events(br#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#);
    assert!(
        suppressed.is_empty(),
        "expected decoy delta to be suppressed, got {suppressed:?}"
    );
    assert!(
        !decloaker
            .events(br#"{"type":"content_block_stop","index":0}"#)
            .is_empty(),
        "expected content_block_stop not suppressed"
    );
    assert!(
        decloaker.decoy_blocks.is_empty(),
        "decoyBlocks should be cleared on content_block_stop, got {:?}",
        decloaker.decoy_blocks
    );

    let tail = join_events(
        &decloaker.events(br#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#),
    );
    assert!(
        tail.contains(r#""stop_reason":"end_turn""#),
        "expected stop_reason rewritten to end_turn: {tail}"
    );
}

#[test]
fn decloak_response_body_decloaks_tools() {
    // go: internal/proxy/executor/claude_decloak_test.go::TestDecloakClaudeResponseBody_DecloaksTools
    let body = br#"{
        "id": "msg_123", "type": "message", "role": "assistant",
        "content": [
            {"type": "text", "text": "calling tools"},
            {"type": "tool_use", "id": "toolu_1", "name": "my_calc_ide", "input": {"a": 1}},
            {"type": "tool_use", "id": "toolu_2", "name": "untracked_tool", "input": {"x": 2}}
        ]
    }"#;
    let out = String::from_utf8(decloak_claude_response_body(
        body,
        &map(&[("my_calc_ide", "my_calc")]),
    ))
    .unwrap();
    assert!(
        out.contains(r#""name":"my_calc""#),
        "my_calc_ide should be decloaked to my_calc: {out}"
    );
    assert!(
        !out.contains("my_calc_ide"),
        "my_calc_ide should not be present: {out}"
    );
    assert!(
        out.contains(r#""name":"untracked_tool""#),
        "untracked_tool should pass through: {out}"
    );
}

#[test]
fn decloak_response_body_converts_decoys_and_fixes_stop_reason() {
    // go: internal/proxy/executor/claude_decloak_test.go::TestDecloakClaudeResponseBody_ConvertsDecoysAndFixesStopReason
    let body = br#"{
        "id": "msg_1", "type": "message", "role": "assistant", "stop_reason": "tool_use",
        "content": [{"type": "tool_use", "id": "t1", "name": "Task", "input": {}}]
    }"#;
    let out = String::from_utf8(decloak_claude_response_body(
        body,
        &map(&[("calc_ide", "calc")]),
    ))
    .unwrap();
    assert!(
        out.contains(r#""type":"text""#) && out.contains("[Tool Task is unavailable]"),
        "expected decoy converted to text notice: {out}"
    );
    assert!(
        !out.contains("\"tool_use\""),
        "expected decoy tool_use and stop_reason gone: {out}"
    );
    assert!(
        out.contains(r#""stop_reason":"end_turn""#),
        "expected stop_reason end_turn: {out}"
    );
}

#[test]
fn stream_decloaker_decoy_start_bad_index_shapes_no_panic() {
    // go: internal/proxy/executor/claude_decloak_test.go::TestClaudeStreamDecloaker_DecoyStartBadIndexShapesNoPanic
    let cases = [
        (
            "control_valid_index",
            r#"{"type":"content_block_start","index":7,"content_block":{"type":"tool_use","id":"t1","name":"Task"}}"#,
            r#""index":7"#,
        ),
        (
            "missing_index",
            r#"{"type":"content_block_start","content_block":{"type":"tool_use","id":"t1","name":"Task"}}"#,
            r#""index":0"#,
        ),
        (
            "null_index",
            r#"{"type":"content_block_start","index":null,"content_block":{"type":"tool_use","id":"t1","name":"Task"}}"#,
            r#""index":0"#,
        ),
        (
            "string_index",
            r#"{"type":"content_block_start","index":"1","content_block":{"type":"tool_use","id":"t1","name":"Task"}}"#,
            r#""index":0"#,
        ),
        (
            "float_index",
            r#"{"type":"content_block_start","index":1.5,"content_block":{"type":"tool_use","id":"t1","name":"Task"}}"#,
            r#""index":1"#,
        ),
        (
            "absurd_index",
            r#"{"type":"content_block_start","index":1e30,"content_block":{"type":"tool_use","id":"t1","name":"Task"}}"#,
            "",
        ),
    ];
    for (name, payload, want_index) in cases {
        let events = ClaudeStreamDecloaker::new(HashMap::new()).events(payload.as_bytes());
        assert_eq!(
            events.len(),
            2,
            "{name}: expected converted start + synthetic text_delta, got {events:?}"
        );
        assert!(
            String::from_utf8_lossy(&events[0].payload).contains(r#""type":"text""#),
            "{name}: expected decoy block start converted to text"
        );
        let delta = String::from_utf8_lossy(&events[1].payload);
        assert!(
            events[1].event_type == "content_block_delta"
                && delta.contains("[Tool Task is unavailable]"),
            "{name}: {delta}"
        );
        assert!(
            want_index.is_empty() || delta.contains(want_index),
            "{name}: expected synthetic delta to carry {want_index}: {delta}"
        );
    }
}

#[test]
fn stream_decloaker_decoy_bad_index_suppression_follows_same_default() {
    // go: internal/proxy/executor/claude_decloak_test.go::TestClaudeStreamDecloaker_DecoyBadIndexSuppressionFollowsSameDefault
    let mut decloaker = ClaudeStreamDecloaker::new(HashMap::new());
    let start = r#"{"type":"content_block_start","content_block":{"type":"tool_use","id":"t1","name":"Bash"}}"#;
    assert_eq!(
        decloaker.events(start.as_bytes()).len(),
        2,
        "expected converted start + synthetic delta"
    );
    assert!(
        decloaker.decoy_blocks.len() == 1 && decloaker.decoy_blocks.contains(&0),
        "decoy start with no index should register block 0, got {:?}",
        decloaker.decoy_blocks
    );
    let delta =
        r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{}"}}"#;
    assert!(
        decloaker.events(delta.as_bytes()).is_empty(),
        "expected index-less decoy delta suppressed on the same default"
    );
    assert_eq!(
        decloaker.events(br#"{"type":"content_block_stop"}"#).len(),
        1,
        "expected content_block_stop forwarded"
    );
    assert!(
        decloaker.decoy_blocks.is_empty(),
        "decoy block not cleared on index-less stop, got {:?}",
        decloaker.decoy_blocks
    );
}
