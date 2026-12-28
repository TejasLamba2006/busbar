use busbar_translator::claude::sanitize_request;
use serde_json::json;

#[test]
fn test_sanitize_claude_passthrough_drops_caller_outside_tool_use() {
    let body = json!({"messages":[
        {"role":"user","content":[{"type":"text","text":"hi","caller":{"type":"agent"}}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"toolu_01abc","name":"Read","input":{},"caller":{"type":"agent","agent_id":"a1"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_01abc","content":[{"type":"text","text":"ok","caller":{"type":"agent"}}]}]}
    ]});
    let output = sanitize_request(&body, false);
    assert_eq!(output["messages"].as_array().unwrap().len(), 3);
    assert!(output.pointer("/messages/0/content/0/caller").is_none());
    assert_eq!(
        output.pointer("/messages/1/content/0/caller/type"),
        Some(&json!("agent"))
    );
    assert!(
        output
            .pointer("/messages/2/content/0/content/0/caller")
            .is_none()
    );
}

#[test]
fn test_sanitize_claude_passthrough_valid_caller_untouched() {
    let body = json!({"messages":[
        {"role":"user","content":"hi"},
        {"role":"assistant","content":[{"type":"tool_use","id":"toolu_01abc","name":"Read","input":{},"caller":{"type":"agent"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_01abc","content":"ok"}]}
    ]});
    let output = sanitize_request(&body, false);
    assert_eq!(
        output["messages"][1]["content"][0]["caller"],
        body["messages"][1]["content"][0]["caller"]
    );
}
