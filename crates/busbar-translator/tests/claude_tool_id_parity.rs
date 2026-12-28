use busbar_translator::claude::{sanitize_request, sanitize_tool_id};
use serde_json::json;

#[test]
fn test_sanitize_claude_tool_id() {
    for id in ["toolu_01abc", "call_1", "abc-DEF_123", ""] {
        assert_eq!(sanitize_tool_id(id), id);
    }
    for id in ["call.a:b", "toolu/1", "id with space", "訊息1"] {
        let sanitized = sanitize_tool_id(id);
        assert!(!sanitized.is_empty());
        assert!(
            sanitized
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        );
        assert_eq!(sanitize_tool_id(id), sanitized);
    }
}

#[test]
fn test_sanitize_claude_passthrough_rewrites_foreign_tool_ids() {
    let body = json!({"messages":[
        {"role":"assistant","content":[{"type":"tool_use","id":"call.a:b","name":"Read","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"call.a:b","content":"ok"}]}
    ]});
    let output = sanitize_request(&body, false);
    let use_id = output["messages"][0]["content"][0]["id"].as_str().unwrap();
    let result_id = output["messages"][1]["content"][0]["tool_use_id"]
        .as_str()
        .unwrap();
    assert!(
        use_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    );
    assert_eq!(use_id, result_id);
}
