use busbar_translator::claude::drop_claude_code_identity;
use serde_json::json;

#[test]
fn test_sanitize_claude_passthrough_drops_claude_code_identity_system() {
    let body = json!({"system":"You are Claude Code, version x"});
    assert!(drop_claude_code_identity(&body).get("system").is_none());
}
#[test]
fn test_sanitize_claude_passthrough_keeps_non_identity_system() {
    let body = json!({"system":"You are a helpful assistant"});
    assert_eq!(drop_claude_code_identity(&body), body);
}
#[test]
fn test_sanitize_claude_passthrough_preserves_agent_sdk_user_prompt() {
    let body = json!({"system":[{"type":"text","text":"You are Claude Code, version x"},{"type":"text","text":"Real SDK prompt"}]});
    let output = drop_claude_code_identity(&body);
    assert_eq!(output["system"].as_array().unwrap().len(), 1);
    assert_eq!(output["system"][0]["text"], "Real SDK prompt");
}
#[test]
fn test_sanitize_claude_passthrough_drops_array_leading_identity() {
    let body = json!({"system":[{"type":"text","text":"You are Claude Code, version x"},{"type":"text","text":"keep"}]});
    assert_eq!(
        drop_claude_code_identity(&body)["system"][0]["text"],
        "keep"
    );
}
#[test]
fn test_sanitize_claude_passthrough_drops_all_identity_array_deletes_key() {
    let body = json!({"system":[{"type":"text","text":"You are Claude Code, version x"}]});
    assert!(drop_claude_code_identity(&body).get("system").is_none());
}
#[test]
fn test_sanitize_claude_passthrough_keeps_text_appended_after_identity_banner() {
    let body = json!({"system":"You are Claude Code, Anthropic's official CLI for Claude.\n\nIMPORTANT REMINDER: answer in French.","messages":[{"role":"user","content":"hi"}],"model":"claude-sonnet-4-5"});
    let output = busbar_translator::claude::sanitize_request(&body, false);
    assert!(!output.to_string().contains("You are Claude Code"));
    assert!(output.to_string().contains("IMPORTANT REMINDER"));
}
#[test]
fn test_sanitize_claude_passthrough_keeps_lifted_system_turn_under_banner() {
    let body = json!({"system":"You are Claude Code, Anthropic's official CLI for Claude.","messages":[{"role":"user","content":"one"},{"role":"assistant","content":"two"},{"role":"system","content":"IMPORTANT REMINDER: answer in French."},{"role":"user","content":"three"}],"model":"claude-sonnet-4-5","max_tokens":64});
    let output = busbar_translator::claude::sanitize_request(&body, false);
    assert!(!output.to_string().contains("You are Claude Code"));
    assert!(output.to_string().contains("IMPORTANT REMINDER"));
}
