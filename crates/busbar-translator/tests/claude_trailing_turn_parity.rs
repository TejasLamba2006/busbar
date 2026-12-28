use busbar_translator::claude::{
    drop_non_contentful_messages, ensure_sanitized_trailing_user_turn, intentional_prefill,
    sanitize_request,
};
use serde_json::{Value, json};

#[test]
fn test_sanitize_claude_passthrough_cleanup_induced_assistant_tail() {
    let body = json!({"model":"claude-opus-5","messages":[
        {"role":"user","content":[{"type":"text","text":"hi"}]},
        {"role":"assistant","content":[{"type":"text","text":"working on it"}]},
        {"role":"user","content":[{"type":"text","text":"   "}]}
    ]});
    let output = sanitize_request(&body, false);
    let messages = output["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["content"][0]["text"], "Continue.");
}

#[test]
fn test_sanitize_claude_passthrough_client_prefill_preserved() {
    let body = json!({"model":"claude-opus-5","messages":[
        {"role":"user","content":[{"type":"text","text":"Write a haiku"}]},
        {"role":"assistant","content":[{"type":"text","text":"Once upon a"}]}
    ]});
    let output = sanitize_request(&body, true);
    assert_eq!(output["messages"].as_array().unwrap().len(), 2);
    assert_eq!(output["messages"][1]["role"], "assistant");
    assert!(!output.to_string().contains("Continue."));
}

#[test]
fn test_claude_intentional_prefill() {
    for (body, expected) in [
        (
            json!({"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"prefill"}]}),
            true,
        ),
        (
            json!({"messages":[{"role":"assistant","content":"x"},{"role":"user","content":"hi"}]}),
            false,
        ),
        (
            json!({"contents":[{"role":"user","parts":[]},{"role":"model","parts":[]}]}),
            true,
        ),
        (
            json!({"input":[{"role":"user","content":"hi"},{"role":"assistant","content":"prefill"}]}),
            true,
        ),
        (
            json!({"input":[{"role":"assistant","content":"x"},{"type":"function_call_output","call_id":"c1"}]}),
            false,
        ),
        (json!({"model":"claude-opus-5"}), false),
    ] {
        assert_eq!(intentional_prefill(&body), expected, "{body}");
    }
}

#[test]
fn test_ensure_trailing_user_turn_body() {
    let assistant = json!({"messages":[{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"text","text":"partial"}]}]});
    let repaired = ensure_sanitized_trailing_user_turn(&assistant, false);
    assert_eq!(repaired["messages"][2]["content"][0]["text"], "Continue.");
    assert_eq!(
        ensure_sanitized_trailing_user_turn(&assistant, true),
        assistant
    );
    let user =
        json!({"messages":[{"role":"assistant","content":"hi"},{"role":"user","content":"go on"}]});
    assert_eq!(ensure_sanitized_trailing_user_turn(&user, false), user);
}

#[test]
fn test_same_tail_compares_by_value_not_by_json_text() {
    let message = json!({"role":"user","content":"again"});
    let duplicate = message.clone();
    assert_eq!(message, duplicate);
    let messages = json!([
        {"role":"user","content":"hi"},
        {"role":"user","content":"again"}
    ]);
    let normalized = drop_non_contentful_messages(messages.as_array().unwrap(), false);
    assert_eq!(normalized.len(), 2);
    assert_eq!(normalized[1]["content"], "again");
    assert!(Value::is_object(&normalized[1]));
}
