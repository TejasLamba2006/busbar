use busbar_translator::claude::{drop_non_contentful_messages, is_contentful_block};
use serde_json::json;

#[test]
fn test_sanitize_claude_passthrough_thinking_retention() {
    let valid_sig = "EpwGCukGAXLI2nxw";
    let cases = [
        (
            json!([{"type":"thinking","thinking":"","signature":valid_sig},{"type":"tool_use","id":"toolu_01","name":"Bash","input":{}}]),
            2,
        ),
        (
            json!([{"type":"thinking","thinking":"secret","signature":"invalid"},{"type":"tool_use","id":"toolu_01","name":"Bash","input":{}}]),
            1,
        ),
        (
            json!([{"type":"redacted_thinking","data":"opaque"},{"type":"tool_use","id":"toolu_01","name":"Bash","input":{}}]),
            2,
        ),
    ];
    for (content, want_count) in cases {
        let message = json!({"role":"assistant","content":content});
        let output = drop_non_contentful_messages(std::slice::from_ref(&message), true);
        if want_count == 1 {
            assert_eq!(output.len(), 1);
            assert_eq!(output[0]["content"].as_array().unwrap().len(), 1);
            assert_eq!(output[0]["content"][0]["type"], "tool_use");
        } else {
            assert_eq!(output[0]["content"].as_array().unwrap().len(), want_count);
        }
    }
    assert!(is_contentful_block(
        &json!({"type":"redacted_thinking","data":"opaque"})
    ));
}
