use busbar_translator::claude::{sanitize_request, should_use_mid_conversation_system};
use serde_json::{Value, json};

#[test]
fn test_sanitize_claude_passthrough_lifts_mid_array_system_turn() {
    let body = json!({"model":"m","max_tokens":16,"system":"base rules","messages":[
        {"role":"user","content":"one"},
        {"role":"assistant","content":"two"},
        {"role":"system","content":"The user has not heard from you in a while."},
        {"role":"user","content":"three"}
    ]});
    let output = sanitize_request(&body, false);
    let messages = output["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(output["system"], "base rules");
    assert_eq!(messages[2]["content"][0]["text"], "three");
    assert!(
        messages[2]["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("has not heard from you")
    );
}

#[test]
fn test_sanitize_claude_passthrough_lifts_system_turn_into_previous_user() {
    let body = json!({"model":"m","max_tokens":16,"system":"base","messages":[
        {"role":"user","content":"one"},
        {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]},
        {"role":"system","content":"reminder"}
    ]});
    let output = sanitize_request(&body, false);
    let messages = output["messages"].as_array().unwrap();
    assert_eq!(output["system"], "base");
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2]["content"][0]["type"], "tool_result");
    assert!(
        messages[2]["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("reminder")
    );
}

#[test]
fn test_sanitize_claude_passthrough_lifts_system_blocks() {
    let body = json!({"model":"m","max_tokens":16,"system":[{"type":"text","text":"base"}],"messages":[
        {"role":"user","content":"one"},
        {"role":"assistant","content":"two"},
        {"role":"system","content":[{"type":"text","text":"late reminder"}]},
        {"role":"assistant","content":"three"}
    ]});
    let output = sanitize_request(&body, false);
    assert_eq!(output["system"].as_array().unwrap().len(), 2);
    assert_eq!(output["system"][1]["text"], "late reminder");
}

#[test]
fn test_sanitize_claude_passthrough_keeps_bare_object_content_when_lifting() {
    let body = json!({"model":"m","max_tokens":16,"messages":[
        {"role":"user","content":{"type":"text","text":"ORIGINAL"}},
        {"role":"system","content":"REMINDER"}
    ]});
    let output = sanitize_request(&body, false);
    let messages = output["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["content"][0]["text"], "ORIGINAL");
    assert!(
        messages[0]["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("REMINDER")
    );
}

#[test]
fn test_sanitize_claude_passthrough_system_at_head_untouched() {
    let body = json!({"model":"m","max_tokens":16,"messages":[
        {"role":"system","content":"rules"}, {"role":"user","content":"hi"}
    ]});
    assert_eq!(sanitize_request(&body, false), body);
}

#[test]
fn test_sanitize_claude_passthrough_strips_output_config_from_content_turn() {
    let body = json!({"model":"m","max_tokens":16,"messages":[
        {"role":"user","content":"one","output_config":{"format":"text"}},
        {"role":"assistant","content":"two"}
    ]});
    let output = sanitize_request(&body, false);
    let first = &output["messages"][0];
    assert!(first.get("output_config").is_none());
    assert_eq!(first["content"], "one");
    assert!(Value::is_object(first));
}

#[test]
fn test_should_use_mid_conversation_system() {
    let body = json!({"system":"base","tools":[{"name":"Bash"}],"messages":[
        {"role":"user","content":"one"}, {"role":"system","content":"reminder"}
    ]});
    assert!(should_use_mid_conversation_system(
        &body,
        "claude-sonnet-5-5"
    ));
    assert!(!should_use_mid_conversation_system(
        &body,
        "claude-sonnet-4-5"
    ));
}

#[test]
fn test_sanitize_claude_passthrough_for_keeps_mid_conversation_system_on_claude() {
    let body = json!({"model":"claude-sonnet-5-5","provider":"claude","system":"base",
    "tools":[{"name":"Bash"}],"messages":[
        {"role":"user","content":"one"}, {"role":"system","content":"reminder"}
    ]});
    let output = sanitize_request(&body, false);
    assert_eq!(output["messages"].as_array().unwrap().len(), 2);
    assert_eq!(output["messages"][1]["role"], "system");
    assert_eq!(output["messages"][1]["content"], "reminder");
}
