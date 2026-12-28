use busbar_translator::claude::drop_non_contentful_messages;
use serde_json::{Value, json};

#[test]
fn test_drop_non_contentful_claude_messages() {
    let cases = [
        (
            json!([{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"text","text":"yo"}]},{"role":"user","content":[{"type":"text","text":"again"}]}]),
            vec!["user", "assistant", "user"],
        ),
        (
            json!([{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[]},{"role":"user","content":[{"type":"text","text":"again"}]}]),
            vec!["user", "user"],
        ),
        (
            json!([{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"text","text":"   "}]},{"role":"user","content":[{"type":"text","text":"again"}]}]),
            vec!["user", "user"],
        ),
        (
            json!([{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"text","text":"yo"}]},{"role":"user","content":[]}]),
            vec!["user", "assistant", "user"],
        ),
        (
            json!([{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"text","text":"yo"}]}]),
            vec!["user", "assistant", "user"],
        ),
        (json!([{"role":"user","content":[]}]), vec![]),
        (
            json!([{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"EpwGCukGAXLI2nxw"}]},{"role":"user","content":[{"type":"text","text":"again"}]}]),
            vec!["user", "assistant", "user"],
        ),
        (
            json!([{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"invalid_sig"}]},{"role":"user","content":[{"type":"text","text":"again"}]}]),
            vec!["user", "user"],
        ),
        (
            json!([{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"redacted_thinking","data":"data123"}]},{"role":"user","content":[{"type":"text","text":"again"}]}]),
            vec!["user", "assistant", "user"],
        ),
    ];
    for (messages, expected_roles) in cases {
        let filtered = drop_non_contentful_messages(messages.as_array().unwrap(), false);
        let got_roles: Vec<&str> = filtered
            .iter()
            .filter_map(|message| message["role"].as_str())
            .collect();
        assert_eq!(got_roles, expected_roles);
    }
    let prefill = json!([{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"text","text":"yo"}]}]);
    assert_eq!(
        drop_non_contentful_messages(prefill.as_array().unwrap(), true).len(),
        2
    );
    let all_empty: Vec<Value> =
        drop_non_contentful_messages(&[json!({"role":"user","content":[]})], false);
    assert!(all_empty.is_empty());
}
