use busbar_translator::claude::{ensure_trailing_user_turn, intentional_prefill, sanitize_request};
use serde_json::json;

#[test]
fn test_sanitize_claude_passthrough_cleanup_induced_assistant_tail() {
    let body = json!({"messages":[{"role":"user","content":"question"},{"role":"assistant","content":"answer"}]});
    let result = ensure_trailing_user_turn(&body, false);
    assert_eq!(result["messages"].as_array().unwrap().len(), 3);
    assert_eq!(result["messages"][2]["role"], "user");
}
#[test]
fn test_sanitize_claude_passthrough_client_prefill_preserved() {
    let body = json!({"messages":[{"role":"assistant","content":"partial"}]});
    assert_eq!(sanitize_request(&body, true), body);
}
#[test]
fn test_claude_intentional_prefill() {
    assert!(intentional_prefill(
        &json!({"messages":[{"role":"assistant","content":"partial"}]})
    ));
    assert!(!intentional_prefill(
        &json!({"messages":[{"role":"user","content":"hi"}]})
    ));
}
#[test]
fn test_ensure_trailing_user_turn_body() {
    let body = json!({"messages":[{"role":"user","content":"  "}]});
    let result = ensure_trailing_user_turn(&body, false);
    assert_eq!(result["messages"][0]["content"][0]["text"], "Continue.");
}
#[test]
fn test_same_tail_compares_by_value_not_by_json_text() {
    let body = json!({"messages":[{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"user","content":{"text":"hi","type":"text"}}]});
    let result = ensure_trailing_user_turn(&body, false);
    assert_eq!(result["messages"].as_array().unwrap().len(), 2);
}
