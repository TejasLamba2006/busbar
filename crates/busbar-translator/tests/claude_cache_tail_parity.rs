use busbar_translator::claude::anchor_claude_cache;
use serde_json::{Value, json};

fn mark(body: &Value) -> Value {
    anchor_claude_cache(body, body.to_string().len(), "5m")
}

fn marked_at(body: &Value, message: usize, block: usize) -> bool {
    body.pointer(&format!(
        "/messages/{message}/content/{block}/cache_control/type"
    )) == Some(&json!("ephemeral"))
}

fn tool_loop() -> Value {
    json!({
        "model":"claude-sonnet-4-5",
        "system":[{"type":"text","text":"You are an agent."}],
        "tools":[{"name":"read_file"},{"name":"run_command"}],
        "messages":[
            {"role":"user","content":[{"type":"text","text":"Fix bug."}]},
            {"role":"assistant","content":[{"type":"text","text":"Reading."},{"type":"tool_use","id":"t1","name":"read_file","input":{"path":"a"}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"file"}]},
            {"role":"assistant","content":[{"type":"text","text":"Patching."},{"type":"tool_use","id":"t2","name":"run_command","input":{"cmd":"test"}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"a"},{"type":"tool_result","tool_use_id":"t2b","content":"b"}]}
        ]
    })
}

#[test]
fn test_anchor_claude_cache_final_tool_results_take_a_free_slot() {
    let result = mark(&tool_loop());
    assert!(marked_at(&result, 4, 1));
    assert_eq!(
        result["messages"][4]["content"][1]["cache_control"]["ttl"],
        Value::Null
    );
    assert_eq!(result["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(result["tools"][1]["cache_control"]["type"], "ephemeral");
}

#[test]
fn test_anchor_claude_cache_final_tool_results_without_tools() {
    let body = json!({"system":[{"type":"text","text":"sys"}],"messages":[
        {"role":"user","content":[{"type":"text","text":"question"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"t","name":"read","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"result"}]}
    ]});
    let result = mark(&body);
    assert!(marked_at(&result, 2, 0));
    assert_eq!(result["system"][0]["cache_control"]["type"], "ephemeral");
}

#[test]
fn test_anchor_claude_cache_final_tool_results_respect_the_budget() {
    let base = json!({"messages":[
        {"role":"user","content":[{"type":"text","text":"u1","cache_control":{"type":"ephemeral"}}]},
        {"role":"assistant","content":[{"type":"text","text":"a1","cache_control":{"type":"ephemeral"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"r1","cache_control":{"type":"ephemeral"}}]},
        {"role":"assistant","content":[{"type":"text","text":"a2","cache_control":{"type":"ephemeral"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"r2","cache_control":{"type":"ephemeral"}}]}
    ]});
    let result = mark(&base);
    let total = result.to_string().matches("cache_control").count();
    assert!(total <= 4);
    assert!(marked_at(&result, 4, 0));
}

#[test]
fn test_anchor_claude_cache_typed_final_turn_is_untouched() {
    let mut body = tool_loop();
    body["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"assistant","content":[{"type":"text","text":"Done."}]}));
    body["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"user","content":[{"type":"text","text":"Thanks?"}]}));
    let result = mark(&body);
    assert!(
        result["messages"][6]["content"][0]
            .get("cache_control")
            .is_none()
    );
}

#[test]
fn test_anchor_claude_cache_long_typed_tail_takes_a_free_slot() {
    let mut body = tool_loop();
    let long = "context ".repeat(30000);
    body["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"assistant","content":[{"type":"text","text":long}]}));
    body["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"user","content":[{"type":"text","text":"Thanks?"}]}));
    let result = anchor_claude_cache(&body, body.to_string().len(), "5m");
    assert!(marked_at(&result, 6, 0));
}

#[test]
fn test_anchor_claude_cache_long_typed_tail_string_content() {
    let mut body = tool_loop();
    let long = "context ".repeat(30000);
    body["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"assistant","content":[{"type":"text","text":long}]}));
    body["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"user","content":"and the tests?"}));
    let result = anchor_claude_cache(&body, body.to_string().len(), "5m");
    assert!(marked_at(&result, 6, 0));
    assert_eq!(
        result["messages"][6]["content"][0]["text"],
        "and the tests?"
    );
}

#[test]
fn test_anchor_claude_cache_final_tool_results_are_idempotent() {
    let first = mark(&tool_loop());
    let second = mark(&first);
    assert_eq!(first, second);
}
