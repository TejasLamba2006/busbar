use busbar_translator::claude::sanitize_request;
use serde_json::{Value, json};

#[test]
fn test_sanitize_claude_passthrough_container_upload_keeps_turn() {
    let cases = [
        (
            json!([{"type":"container_upload","file_id":"file_abc123"}]),
            1,
        ),
        (
            json!({"type":"container_upload","file_id":"file_abc123"}),
            1,
        ),
        (
            json!([
                {"type":"container_upload","file_id":"file_abc123"},
                {"type":"text","text":"summarise this"}
            ]),
            2,
        ),
    ];
    for (content, want_blocks) in cases {
        let body = json!({"model":"claude-sonnet-4-5","max_tokens":64,
            "messages":[{"role":"user","content":content}]});
        let output = sanitize_request(&body, false);
        let messages = output["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "{output}");
        assert_eq!(messages[0]["role"], "user");
        let content = &messages[0]["content"];
        let blocks: Vec<&Value> = match content {
            Value::Array(blocks) => blocks.iter().collect(),
            Value::Object(_) => vec![content],
            _ => panic!("unexpected content shape: {content}"),
        };
        assert_eq!(blocks.len(), want_blocks, "{output}");
        assert_eq!(blocks[0]["type"], "container_upload");
        assert_eq!(blocks[0]["file_id"], "file_abc123");
    }
}

#[test]
fn test_sanitize_claude_passthrough_drops_genuinely_empty_turns() {
    let cases = [
        (json!([]), true),
        (json!("   "), true),
        (json!([{"type":"text","text":"   "}]), true),
        (
            json!([{"type":"text","text":"hi"},{"type":"text","text":""}]),
            false,
        ),
    ];
    for (content, want_dropped) in cases {
        let body = json!({"model":"claude-sonnet-4-5",
            "messages":[{"role":"user","content":content}]});
        let messages = sanitize_request(&body, false)["messages"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(messages.is_empty(), want_dropped, "{body} => {messages:?}");
    }
}
