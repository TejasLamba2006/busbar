use super::*;
use crate::{body_mentions_tool_output, compress_messages};
use std::borrow::Cow;

fn long_git_diff() -> String {
    format!(
        "diff --git a/file.go b/file.go\n{}",
        "@@ -1 +1 @@ context\n".repeat(110)
    )
}

// go: internal/tokensaver/rtk_gate_test.go::TestRTKGateMatchesEveryCompressibleShape
#[test]
fn gate_matches_every_compressible_shape() {
    let diff = long_git_diff();
    let bodies = [
        (
            "openai tool role",
            json!({"messages":[{"role":"tool","content":diff}]}),
        ),
        (
            "responses function_call_output",
            json!({"messages":[{"type":"function_call_output","output":diff}]}),
        ),
        (
            "claude tool_result",
            json!({"messages":[{"content":[{"type":"tool_result","text":diff}]}]}),
        ),
    ];
    for (name, body) in bodies {
        let bytes = serde_json::to_vec(&body).expect("marshal fixture");
        assert!(body_mentions_tool_output(&bytes), "{name} gates false");
        let (out, changed) = compress_messages(&bytes);
        assert!(changed, "{name}: compress_messages = false");
        assert_ne!(out.as_ref(), bytes.as_slice(), "{name}: body unchanged");
    }
}

// go: internal/tokensaver/rtk_gate_test.go::TestRTKGateSkipsPlainChatBody
#[test]
fn gate_skips_plain_chat_body() {
    let body = br#"{"model":"gpt-5.5","messages":[{"role":"system","content":"You are a helpful assistant."},{"role":"user","content":"Explain how a B-tree keeps its height logarithmic, and when a B+ tree is the better choice."}],"temperature":0.7}"#;
    assert!(
        !body_mentions_tool_output(body),
        "the fast path is unreachable"
    );
    let (out, changed) = compress_messages(body);
    assert!(!changed);
    assert!(
        matches!(out, Cow::Borrowed(b) if std::ptr::eq(b, body.as_slice())),
        "must return the caller's exact bytes"
    );
}

// go: internal/tokensaver/rtk_gate_test.go::TestRTKGateSkipsEscapeSpelling
#[test]
fn gate_escape_spelling_still_walks() {
    let body = format!(
        r#"{{"messages":[{{"role":"\u0074ool","content":{}}}]}}"#,
        serde_json::to_string(&long_git_diff()).expect("quote")
    );
    assert!(
        body_mentions_tool_output(body.as_bytes()),
        "the backslash rule did not fire"
    );
    let (out, changed) = compress_messages(body.as_bytes());
    assert!(changed, "the walk must run and compress");
    assert_ne!(out.as_ref(), body.as_bytes());
}

// go: internal/tokensaver/rtk_gate_test.go::TestRTKGateOverApproximatesToolsArray
#[test]
fn gate_over_approximates_tools_array() {
    let body = br#"{"model":"gpt-5.5","messages":[{"role":"user","content":"what is the weather?"}],"tools":[{"type":"function","function":{"name":"get_weather","parameters":{"type":"object"}}}]}"#;
    assert!(
        body_mentions_tool_output(body),
        "the over-approximation case is not exercised"
    );
    let (out, changed) = compress_messages(body);
    assert!(!changed);
    assert_eq!(out.as_ref(), body.as_slice());
}
