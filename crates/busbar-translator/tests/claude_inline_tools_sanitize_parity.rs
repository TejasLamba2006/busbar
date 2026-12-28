use busbar_translator::claude::sanitize_request;
use serde_json::json;

#[test]
fn test_sanitize_claude_passthrough_keeps_tool_addition_turn() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":"one"},
        {"role":"assistant","content":[{"type":"tool_addition","tool":{"type":"tool_definition","name":"zz","input_schema":{"type":"object","properties":{}}}}]},
        {"role":"user","content":"two"}
    ]});
    assert!(
        sanitize_request(&body, false)
            .to_string()
            .contains("tool_addition")
    );
}

#[test]
fn test_sanitize_claude_passthrough_keeps_tool_removal_turn() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":"one"},
        {"role":"assistant","content":[{"type":"tool_removal","name":"zz"}]},
        {"role":"user","content":"two"}
    ]});
    assert!(
        sanitize_request(&body, false)
            .to_string()
            .contains("tool_removal")
    );
}
