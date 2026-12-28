use busbar_translator::claude::sanitize_request;
use serde_json::json;

#[test]
fn test_sanitize_claude_passthrough_reports_drops() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":[{"type":"text","text":"   "}],"reasoning_content":"x"},
        {"role":"assistant","content":[{"type":"text","text":"ok"}]}
    ]});
    let output = sanitize_request(&body, false);
    assert!(output.to_string().contains("ok"));
    assert!(output.to_string().contains("Continue."));
    assert!(output != body);
}

#[test]
fn test_sanitize_claude_passthrough_clean_body_logs_nothing() {
    let body =
        json!({"model":"m","messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]});
    assert_eq!(sanitize_request(&body, false), body);
}

#[test]
fn test_sanitize_claude_passthrough_trim_only_logs_nothing() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":[{"type":"text","text":"hi"}]},
        {"role":"assistant","content":[{"type":"text","text":"ok   "}]}
    ]});
    let output = sanitize_request(&body, true);
    assert_eq!(output["messages"][1]["content"][0]["text"], "ok");
}

#[test]
fn test_sanitize_claude_passthrough_reports_caller_drop() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":[{"type":"text","text":"hi","caller":"agent"}]}
    ]});
    let output = sanitize_request(&body, false);
    assert!(output["messages"][0]["content"][0].get("caller").is_none());
    assert!(output != body);
}

#[test]
fn test_sanitize_claude_passthrough_blank_block_in_kept_turn() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":[{"type":"text","text":"hi"},{"type":"text","text":"   "}]}
    ]});
    let output = sanitize_request(&body, false);
    assert_eq!(
        output["messages"][0]["content"].as_array().unwrap().len(),
        1
    );
    assert!(output != body);
}
