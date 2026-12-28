use busbar_translator::claude::{anchor_claude_cache, last_cacheable_tool_index};
use serde_json::json;

#[test]
fn test_last_cacheable_tool_index() {
    assert_eq!(last_cacheable_tool_index(&[]), None);
    let tools = vec![
        json!({"name":"a"}),
        json!({"name":"b"}),
        json!({"name":"c","defer_loading":true}),
    ];
    assert_eq!(last_cacheable_tool_index(&tools), Some(1));
    let deferred = vec![
        json!({"name":"mcp_a","defer_loading":true}),
        json!({"name":"mcp_b","defer_loading":true}),
    ];
    assert_eq!(last_cacheable_tool_index(&deferred), None);
}

#[test]
fn test_anchor_claude_cache_moves_from_deferred_tail() {
    let body = json!({"tools":[{"name":"a"},{"name":"b"},{"name":"mcp","defer_loading":true}],"messages":[{"role":"user","content":"hi"}]});
    let result = anchor_claude_cache(&body, 100, "5m");
    assert!(result["tools"][0].get("cache_control").is_none());
    assert_eq!(result["tools"][1]["cache_control"]["type"], "ephemeral");
    assert!(result["tools"][2].get("cache_control").is_none());
}

#[test]
fn test_anchor_claude_cache_all_deferred_no_cache() {
    let body = json!({"tools":[{"name":"mcp_a","defer_loading":true,"cache_control":{}},{"name":"mcp_b","defer_loading":true}],"messages":[{"role":"user","content":"hi"}]});
    let result = anchor_claude_cache(&body, 100, "5m");
    assert!(
        result["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool.get("cache_control").is_none())
    );
}

#[test]
fn test_anchor_claude_cache_strips_client_cache_on_deferred() {
    let body = json!({"tools":[{"name":"mcp_a","defer_loading":true,"cache_control":{"type":"ephemeral"}}],"messages":[{"role":"user","content":"hi"}]});
    assert!(
        anchor_claude_cache(&body, 100, "5m")["tools"][0]
            .get("cache_control")
            .is_none()
    );
}

#[test]
fn test_anchor_claude_cache_normal_no_defer() {
    let body =
        json!({"tools":[{"name":"a"},{"name":"b"}],"messages":[{"role":"user","content":"hi"}]});
    let result = anchor_claude_cache(&body, 100, "5m");
    assert!(result["tools"][0].get("cache_control").is_none());
    assert_eq!(result["tools"][1]["cache_control"]["type"], "ephemeral");
}

#[test]
fn test_anchor_claude_cache_caps_at4_markers() {
    let marker = json!({"type":"ephemeral"});
    let body = json!({"system":[{"type":"text","text":"s"}],"tools":[{"name":"tool"}],"messages":[
        {"role":"user","content":[{"type":"text","text":"u1","cache_control":marker}]},
        {"role":"assistant","content":[{"type":"text","text":"a1","cache_control":marker}]},
        {"role":"user","content":[{"type":"text","text":"u2","cache_control":marker}]},
        {"role":"assistant","content":[{"type":"text","text":"a2","cache_control":marker}]}
    ]});
    let result = anchor_claude_cache(&body, 100, "5m");
    assert_eq!(result.to_string().matches("cache_control").count(), 4);
    assert_eq!(result["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(result["tools"][0]["cache_control"]["type"], "ephemeral");
    assert!(
        result["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );
    assert!(
        result["messages"][1]["content"][0]
            .get("cache_control")
            .is_none()
    );
    assert!(
        result["messages"][2]["content"][0]
            .get("cache_control")
            .is_some()
    );
    assert!(
        result["messages"][3]["content"][0]
            .get("cache_control")
            .is_some()
    );
}

#[test]
fn test_anchor_claude_cache_single_object_content() {
    let body = json!({"messages":[{"role":"user","content":{"type":"text","text":"hello single object","cache_control":{"type":"ephemeral"}}}]});
    let result = anchor_claude_cache(&body, 100, "5m");
    assert!(result["messages"][0]["content"].is_array());
    assert_eq!(
        result["messages"][0]["content"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        result["messages"][0]["content"][0]["text"],
        "hello single object"
    );
    assert!(
        result["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );
}
