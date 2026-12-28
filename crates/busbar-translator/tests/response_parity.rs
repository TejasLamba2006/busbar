use busbar_translator::claude::{
    translate_claude_response_to_openai, translate_openai_response_to_claude,
};
use serde_json::{Value, json};

#[test]
fn claude_response_conversion_preserves_text_reasoning_calls_and_cache_usage() {
    let source = json!({
        "id":"msg_xyz","type":"message","role":"assistant","model":"claude-sonnet-4-5",
        "content":[
            {"type":"thinking","thinking":"Let me calculate."},
            {"type":"text","text":"The answer is 42."},
            {"type":"tool_use","id":"call_1","name":"echo","input":{"val":42}}
        ],
        "stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":2}
    });
    let output = translate_claude_response_to_openai(&source);
    assert_eq!(output["id"], "chatcmpl-msg_xyz");
    assert_eq!(
        output["choices"][0]["message"]["content"],
        "The answer is 42."
    );
    assert_eq!(
        output["choices"][0]["message"]["reasoning_content"],
        "Let me calculate."
    );
    assert_eq!(
        output["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "echo"
    );
    assert_eq!(output["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(output["usage"]["prompt_tokens"], 12);
}

#[test]
fn openai_response_conversion_maps_content_filter_and_nested_cache_usage() {
    let source = json!({
        "id":"chatcmpl-x","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"answer"},"finish_reason":"content_filter"}],
        "usage":{"prompt_tokens":11,"completion_tokens":2,"cache_creation":{"ephemeral_5m_input_tokens":3}}
    });
    let output = translate_openai_response_to_claude(&source);
    assert_eq!(output["stop_reason"], "refusal");
    assert_eq!(output["content"][0]["text"], "answer");
    assert_eq!(output["usage"]["cache_creation_input_tokens"], 3);
}

#[test]
fn response_translation_leaves_native_claude_message_and_structured_tool_correct() {
    let source = json!({"type":"message","role":"assistant","id":"msg_native","content":[{"type":"text","text":"native"}]});
    assert_eq!(translate_openai_response_to_claude(&source), source);

    let structured = json!({
        "id":"msg_structured","model":"claude","content":[{"type":"tool_use","id":"t","name":"busbar_structured_output","input":{"ok":true}}],
        "stop_reason":"tool_use","usage":{"input_tokens":1}
    });
    let output = translate_claude_response_to_openai(&structured);
    assert_eq!(output["choices"][0]["finish_reason"], "stop");
    assert_eq!(output["choices"][0]["message"]["content"], "{\"ok\":true}");

    let _snapshot: Value = structured;
}
