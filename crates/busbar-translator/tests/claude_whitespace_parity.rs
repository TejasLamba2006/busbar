use busbar_translator::claude::{drop_non_contentful_messages, sanitize_request};
use serde_json::{Value, json};

fn tail_texts(messages: &[Value]) -> Vec<&str> {
    messages.last().unwrap()["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect()
}

#[test]
fn test_normalize_claude_final_assistant_whitespace() {
    let cases = [
        (
            json!([{"role":"user","content":"hi"},{"role":"assistant","content":[{"type":"text","text":"answer   "}]}]),
            vec!["answer"],
        ),
        (
            json!([{"role":"assistant","content":[{"type":"text","text":"inside  space"}]}]),
            vec!["inside  space"],
        ),
    ];
    for (messages, expected) in cases {
        assert_eq!(
            tail_texts(&drop_non_contentful_messages(
                messages.as_array().unwrap(),
                true
            )),
            expected
        );
    }
}

#[test]
fn test_normalize_claude_final_assistant_whitespace_string_content() {
    let messages = json!([{"role":"assistant","content":"answer  "}]);
    let normalized = drop_non_contentful_messages(messages.as_array().unwrap(), true);
    assert_eq!(normalized[0]["content"], "answer");
}

#[test]
fn test_sanitize_claude_passthrough_trims_final_assistant_prefill_whitespace() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":"question"},
        {"role":"assistant","content":[{"type":"text","text":"answer   "}]}
    ]});
    let output = sanitize_request(&body, false);
    assert_eq!(output["messages"].as_array().unwrap().len(), 3);
    assert_eq!(output["messages"][1]["content"][0]["text"], "answer");
    assert_eq!(output["messages"][2]["role"], "user");
}

#[test]
fn test_sanitize_claude_passthrough_removes_empty_final_text_block() {
    let body = json!({"messages":[
        {"role":"user","content":"question"},
        {"role":"assistant","content":[{"type":"text","text":"answer"},{"type":"text","text":""}]}
    ]});
    let output = sanitize_request(&body, true);
    assert_eq!(
        output["messages"][1]["content"].as_array().unwrap().len(),
        1
    );
}
