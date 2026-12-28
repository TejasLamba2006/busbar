use busbar_translator::claude::sanitize_request;
use serde_json::json;

#[test]
fn test_sanitize_claude_passthrough_drops_foreign_message_keys() {
    let body = json!({"messages":[
        {"role":"user","content":[{"type":"text","text":"list files"}]},
        {"role":"assistant","reasoning_content":"internal","content":[{"type":"tool_use","id":"toolu_1","name":"bash","input":{"command":"ls"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"README.md"}]}
    ]});
    let output = sanitize_request(&body, false);
    assert_eq!(output["messages"].as_array().unwrap().len(), 3);
    assert!(output["messages"][1].get("reasoning_content").is_none());
    assert_eq!(output["messages"][1]["content"][0]["type"], "tool_use");
}

#[test]
fn test_drop_foreign_message_keys_keeps_unknown_key() {
    let body = json!({"messages":[{"role":"user","content":"hi","cache_config":{"ttl":1}}]});
    let output = sanitize_request(&body, false);
    assert_eq!(output["messages"][0]["cache_config"]["ttl"], 1);
}

#[test]
fn test_drop_foreign_message_keys_removes_known_foreign_key() {
    let body =
        json!({"messages":[{"role":"user","content":"hi","output_config":{"format":"text"}}]});
    let output = sanitize_request(&body, false);
    assert!(output["messages"][0].get("output_config").is_none());
    assert_eq!(output["messages"][0]["content"], "hi");
}

#[test]
fn test_sanitize_claude_passthrough_clean_body_untouched() {
    let body = json!({"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"hello"},{"role":"user","content":"again"}]});
    assert_eq!(sanitize_request(&body, false), body);
}
