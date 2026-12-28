use busbar_translator::claude::{is_contentful_block, sanitize_request};
use serde_json::{Value, json};

#[test]
fn test_known_empty_block_unknown_type_is_content() {
    let cases = [
        (json!({"type":"future_block","payload":1}), true),
        (json!({"type":"text","text":"  "}), false),
        (json!({"type":"text","text":"hi"}), true),
        (json!({"type":"thinking","thinking":"x"}), false),
        (json!({"type":"tool_use","name":"Bash","input":null}), true),
        (json!({"type":"tool_result","content":[]}), true),
    ];
    for (block, expected) in cases {
        assert_eq!(is_contentful_block(&block), expected, "{block}");
    }
}

#[test]
fn test_sanitize_claude_passthrough_unknown_block_is_untouched() {
    let body = json!({"model":"claude-sonnet-4-5","max_tokens":64,"messages":[
        {"role":"user","content":"hi"},
        {"role":"assistant","content":[{"type":"future_block","payload":1}]},
        {"role":"user","content":"again"}
    ]});
    assert_eq!(sanitize_request(&body, false), body);
}

#[test]
fn test_known_empty_block_tool_result_is_never_empty() {
    let contents = [
        Some(json!([])),
        Some(json!("")),
        Some(json!("  ")),
        Some(json!("42")),
        Some(json!([{"type":"text","text":"hi"}])),
        None,
    ];
    for content in contents {
        let mut block = json!({"type":"tool_result","tool_use_id":"toolu_1"});
        if let Some(content) = content {
            block["content"] = content;
        }
        assert!(is_contentful_block(&block), "{block}");
    }
}

#[test]
fn test_sanitize_claude_passthrough_empty_tool_result_keeps_pairing() {
    let body = json!({"model":"claude-sonnet-4-5","max_tokens":64,"messages":[
        {"role":"user","content":[{"type":"text","text":"run it"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":[]}]}
    ]});
    let messages = sanitize_request(&body, false)["messages"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(messages.len(), 3);
    for (message, expected_type) in messages.iter().zip(["text", "tool_use", "tool_result"]) {
        assert_eq!(message["content"][0]["type"], expected_type);
    }
    assert!(messages.iter().all(Value::is_object));
}
