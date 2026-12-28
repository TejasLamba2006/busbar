use super::*;
use crate::prompts::{inject_system_prompt, inject_system_prompt_claude};
use crate::{compress_messages, compress_messages_with_config};

// go: internal/tokensaver/determinism_test.go::TestTokensaverSystemPromptsAreDeterministic
#[test]
fn system_prompts_are_deterministic() {
    let chat = || {
        let mut b: Value = serde_json::from_str(r#"{"model":"gpt-4o","messages":[{"role":"system","content":"You are helpful"},{"role":"user","content":"hello"}],"temperature":0.7,"max_tokens":100}"#).expect("fixture");
        (
            inject_system_prompt(&mut b, "Respond tersely."),
            b.to_string().into_bytes(),
        )
    };
    let responses = || {
        let mut b: Value = serde_json::from_str(r#"{"model":"gpt-5.3-codex","input":[{"type":"message","role":"system","content":[{"type":"input_text","text":"base instructions"}]},{"type":"message","role":"user","content":[{"type":"input_text","text":"ping"}]}],"store":false}"#).expect("fixture");
        (
            inject_system_prompt(&mut b, "Respond tersely."),
            b.to_string().into_bytes(),
        )
    };
    let claude = || {
        let mut b: Value = serde_json::from_str(r#"{"model":"claude-sonnet-4-5","system":[{"type":"text","text":"base"}],"messages":[{"role":"user","content":"hello"}],"max_tokens":1024}"#).expect("fixture");
        (
            inject_system_prompt_claude(&mut b, "Respond tersely."),
            b.to_string().into_bytes(),
        )
    };
    let rtk = || {
        let content = " 1\tfunc example() {\n 2\t\tline := 1\n 3\t\treturn\n 4\t}\n".repeat(30);
        let body = format!(
            r#"{{"model":"gpt-4o","messages":[{{"role":"user","content":"view file"}},{{"role":"tool","tool_call_id":"call_1","content":{}}}],"temperature":0.5,"top_p":0.9}}"#,
            serde_json::to_string(&content).expect("quote")
        );
        let (out, changed) =
            compress_messages_with_config(body.as_bytes(), &RTKConfig::default(), None);
        (changed, out.into_owned())
    };
    type Call<'a> = &'a dyn Fn() -> (bool, Vec<u8>);
    let calls: [(&str, Call); 4] = [
        ("chat", &chat),
        ("responses", &responses),
        ("claude", &claude),
        ("rtk", &rtk),
    ];
    for (name, call) in calls {
        let (did, first) = call();
        assert!(did, "{name}: expected modification");
        for i in 0..50 {
            let (did, got) = call();
            assert!(did, "{name} call {i}: expected modification");
            assert_eq!(first, got, "{name} call {i} output differed");
        }
    }
}

// go: internal/tokensaver/preserve_numbers_test.go::TestCompressMessages_PreservesNumericFields
#[test]
fn compress_messages_preserves_numeric_fields() {
    let big = format!(
        "  main\n* feature/rtk\n  release\n{}",
        "noise line\n".repeat(200)
    );
    let body = format!(
        r#"{{"model":"gpt-4o","temperature":0.7,"top_p":1,"large_id":9007199254740993,"messages":[{{"role":"user","content":"hi"}},{{"role":"assistant","tool_calls":[{{"id":"t1","type":"function","function":{{"name":"bash","arguments":"{{\"command\":\"git branch\"}}"}}}}]}},{{"role":"tool","tool_call_id":"t1","content":{}}}]}}"#,
        serde_json::to_string(&big).expect("quote")
    );
    let (out, changed) = compress_messages(body.as_bytes());
    assert!(changed, "expected compression to apply");
    let m: Value = serde_json::from_slice(&out).expect("re-marshal invalid");
    assert_eq!(m["temperature"].as_f64(), Some(0.7));
    assert_eq!(m["top_p"].as_f64(), Some(1.0));
    let text = String::from_utf8(out.into_owned()).expect("utf8");
    assert!(
        text.contains("9007199254740993"),
        "large int lost precision: {text}"
    );
}

// go: internal/tokensaver/noop_reserialization_test.go::TestUnrecognizedToolOutputNoopPreservesOriginalBody
#[test]
fn unrecognized_tool_output_noop_preserves_original_body() {
    let quoted = serde_json::to_string(&"repetitive log line\n".repeat(300)).expect("quote");
    let cfg = RTKConfig {
        deduplicate: false,
        ..RTKConfig::default()
    };
    for (name, body) in [
        (
            "OpenAI tool content string",
            format!(r#"{{ "messages" : [ {{ "content" : {quoted}, "role" : "tool" }} ] }}"#),
        ),
        (
            "OpenAI tool content array",
            format!(
                r#"{{ "messages" : [ {{ "content" : [ {{ "text" : {quoted}, "type" : "text" }} ], "role" : "tool" }} ] }}"#
            ),
        ),
        (
            "Responses output string",
            format!(
                r#"{{ "input" : [ {{ "output" : {quoted}, "type" : "function_call_output" }} ] }}"#
            ),
        ),
        (
            "Responses output array",
            format!(
                r#"{{ "input" : [ {{ "output" : [ {{ "text" : {quoted}, "type" : "text" }} ], "type" : "function_call_output" }} ] }}"#
            ),
        ),
        (
            "Claude tool result text",
            format!(
                r#"{{ "messages" : [ {{ "content" : [ {{ "text" : {quoted}, "type" : "tool_result" }} ], "role" : "assistant" }} ] }}"#
            ),
        ),
        (
            "Claude tool result content string",
            format!(
                r#"{{ "messages" : [ {{ "content" : [ {{ "content" : {quoted}, "type" : "tool_result" }} ], "role" : "assistant" }} ] }}"#
            ),
        ),
        (
            "Claude tool result nested content array",
            format!(
                r#"{{ "messages" : [ {{ "content" : [ {{ "content" : [ {{ "text" : {quoted}, "type" : "text" }} ], "type" : "tool_result" }} ], "role" : "assistant" }} ] }}"#
            ),
        ),
    ] {
        let (got, changed) = compress_messages_with_config(body.as_bytes(), &cfg, None);
        assert!(
            !changed,
            "{name}: unrecognized commandless output reported a change"
        );
        assert_eq!(
            got.as_ref(),
            body.as_bytes(),
            "{name}: no-op compression re-encoded the request body"
        );
    }
}
