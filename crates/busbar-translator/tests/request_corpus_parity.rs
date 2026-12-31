use busbar_translator::{
    claude::{translate_claude_to_openai_request, translate_openai_to_claude_request},
    shared::ensure_tool_call_ids,
    thinking::budget_to_level,
};
use serde_json::{Value, json};

#[test]
fn test_strip_anthropic_billing_header() {
    let translated = translate_claude_to_openai_request(
        &json!({"system":"x-anthropic-billing-header: k\nBe concise","messages":[{"role":"user","content":"hi"}]}),
    );
    assert_eq!(translated["messages"][0]["content"], "Be concise");
}
#[test]
fn test_parse_system_prompt() {
    let translated = translate_claude_to_openai_request(
        &json!({"system":[{"type":"text","text":"Part A"},{"type":"text","text":"Part B"}],"messages":[{"role":"user","content":"hi"}]}),
    );
    assert_eq!(translated["messages"][0]["role"], "system");
    assert_eq!(translated["messages"][0]["content"], "Part A\nPart B");
}
#[test]
fn test_system_reminder_text() {
    let translated = translate_openai_to_claude_request(
        &json!({"messages":[{"role":"system","content":"Be concise"},{"role":"user","content":"hi"}]}),
    );
    assert_eq!(translated["system"], "Be concise");
}
#[test]
fn test_collapse_text_parts() {
    let translated = translate_claude_to_openai_request(
        &json!({"messages":[{"role":"user","content":[{"type":"text","text":"hello"},{"type":"text","text":"world"}]}]}),
    );
    assert_eq!(translated["messages"][0]["content"], "hello\nworld");
    let multimodal = translate_claude_to_openai_request(
        &json!({"messages":[{"role":"user","content":[{"type":"text","text":"hello"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"eA=="}}]}]}),
    );
    assert!(multimodal["messages"][0]["content"].is_array());
}
#[test]
fn test_convert_tool_choice() {
    let source = json!({"tool_choice":{"type":"tool","name":"get_weather"},"messages":[{"role":"user","content":"hi"}]});
    assert_eq!(
        translate_claude_to_openai_request(&source)["tool_choice"]["function"]["name"],
        "get_weather"
    );
    let auto = json!({"tool_choice":{"type":"any"},"messages":[{"role":"user","content":"hi"}]});
    assert_eq!(
        translate_claude_to_openai_request(&auto)["tool_choice"],
        "required"
    );
}
// go: internal/translator/request_test.go::TestFixMissingToolResponsesOpenAI
#[test]
fn test_fix_missing_tool_responses_openai() {
    let converted = translate_claude_to_openai_request(
        &json!({"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"c1","name":"read","input":{}}]}]}),
    );
    assert_eq!(converted["messages"].as_array().unwrap().len(), 2);
    assert_eq!(converted["messages"][1]["role"], "tool");
    assert_eq!(
        converted["messages"][1]["content"],
        "[No response received]"
    );
}
#[test]
fn test_ensure_tool_call_ids_missing_id_repaired() {
    let mut messages = vec![
        json!({"role":"assistant","tool_calls":[{"id":"call_abc"}]}),
        json!({"role":"tool","content":"ok"}),
    ];
    ensure_tool_call_ids(&mut messages);
    assert_eq!(messages[1]["tool_call_id"], "call_abc");
}
#[test]
fn test_convert_claude_message_tool_result_array_content() {
    let output = translate_claude_to_openai_request(
        &json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"c1","content":[{"type":"text","text":"result text"}]}]}]}),
    );
    assert_eq!(output["messages"][0]["content"], "result text");
}
#[test]
fn test_convert_claude_message_tool_result_raw_content() {
    let output = translate_claude_to_openai_request(
        &json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"c1","content":{"raw":true}}]}]}),
    );
    assert_eq!(output["messages"][0]["content"], "{\"raw\":true}");
}
#[test]
fn test_convert_claude_message_tool_result_image_hoisting() {
    let output = translate_claude_to_openai_request(
        &json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"c1","content":[{"type":"text","text":"Screenshot captured"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGVsbG8="}}]}]}]}),
    );
    assert_eq!(output["messages"][0]["role"], "tool");
    assert_eq!(output["messages"][1]["role"], "user");
    assert_eq!(
        output["messages"][1]["content"][0]["text"],
        "[Image from tool result c1]"
    );
    assert!(
        output["messages"][1]["content"][1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .contains("base64,aGVsbG8=")
    );
}
#[test]
fn test_convert_claude_message_empty_blocks() {
    let output = translate_claude_to_openai_request(
        &json!({"messages":[{"role":"user","content":[]},{"role":"assistant","content":[]}]}),
    );
    assert_eq!(output["messages"].as_array().unwrap().len(), 1);
    assert_eq!(output["messages"][0]["role"], "assistant");
}
#[test]
fn test_budget_to_level() {
    for (budget, want) in [
        (24576, "high"),
        (30000, "xhigh"),
        (8192, "medium"),
        (10000, "medium"),
        (1024, "low"),
        (100, "minimal"),
        (0, ""),
    ] {
        assert_eq!(budget_to_level(budget), want);
    }
}
#[test]
fn test_convert_claude_message_thinking_block() {
    let output = translate_claude_to_openai_request(
        &json!({"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"Let me reason"},{"type":"text","text":"answer"},{"type":"tool_use","id":"c1","name":"Bash","input":{"cmd":"ls"}}]}]}),
    );
    assert_eq!(output["messages"][0]["role"], "assistant");
    assert_eq!(output["messages"][0]["reasoning_content"], "Let me reason");
    assert_eq!(output["messages"][0]["content"], "answer");
    assert_eq!(
        output["messages"][0]["tool_calls"][0]["function"]["name"],
        "Bash"
    );
}
// go: internal/translator/request_test.go::TestTranslateClaudeToOpenAI_ThinkingConfig
#[test]
fn test_translate_claude_to_openai_thinking_config() {
    let output = translate_claude_to_openai_request(
        &json!({"model":"claude-3-5-sonnet","thinking":{"type":"enabled","budget_tokens":20000},"messages":[{"role":"user","content":"hello"}]}),
    );
    assert_eq!(output["reasoning_effort"], "high");
}
#[test]
fn test_default_claude_tool_type() {
    let output = translate_claude_to_openai_request(
        &json!({"tools":[{"name":"lookup","input_schema":{"type":"object"}},{"name":"computer","type":"computer_use"}],"messages":[]}),
    );
    assert_eq!(output["tools"][0]["type"], "function");
    assert_eq!(output["tools"][1]["type"], "function");
    let typed = busbar_translator::claude::default_tool_types(
        &json!({"tools":[{"name":"lookup"},{"name":"computer","type":"computer_use"}]}),
    );
    assert_eq!(typed["tools"][0]["type"], "custom");
    assert_eq!(typed["tools"][1]["type"], "computer_use");
}
// go: internal/translator/request_test.go::TestTranslateClaudeToOpenAI_AdaptiveEffortNormalization
// Go lowered `xhigh` to `high`; Busbar 1 keeps it for a model that has it.
#[test]
fn test_translate_claude_to_openai_adaptive_effort_normalization() {
    for (effort, want) in [("auto", "high"), ("xhigh", "xhigh"), ("max", "max"), ("low", "low")] {
        let source = json!({"model":"claude-3-7-sonnet","thinking":{"type":"adaptive"},"output_config":{"effort":effort},"messages":[{"role":"user","content":"hi"}]});
        assert_eq!(
            translate_claude_to_openai_request(&source)["reasoning_effort"],
            want
        );
    }
}
// go: internal/translator/request_test.go::TestTranslateClaudeToOpenAI_DocumentBlock
#[test]
fn test_translate_claude_to_openai_document_block() {
    let source = json!({"messages":[{"role":"user","content":[{"type":"text","text":"explain document"},{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"JVBERi0xLjQK"}}]}]});
    let output = translate_claude_to_openai_request(&source);
    assert_eq!(
        output
            .pointer("/messages/0/content/1/file/file_data")
            .and_then(Value::as_str),
        Some("data:application/pdf;base64,JVBERi0xLjQK")
    );
}

#[test]
fn test_convert_tool_choice_none_is_preserved() {
    let body = json!({"tool_choice":{"type":"none"},"messages":[{"role":"user","content":"hi"}]});
    assert_eq!(
        translate_claude_to_openai_request(&body)["tool_choice"],
        "none"
    );
}

#[test]
fn test_convert_tool_choice_policy_shapes() {
    for (choice, expected) in [
        (json!({"type":"auto"}), json!("auto")),
        (json!({"type":"any"}), json!("required")),
        (json!({"type":"none"}), json!("none")),
        (
            json!({"type":"tool","name":"probe"}),
            json!({"type":"function","function":{"name":"probe"}}),
        ),
    ] {
        let body = json!({"tool_choice":choice,"messages":[{"role":"user","content":"hi"}]});
        assert_eq!(
            translate_claude_to_openai_request(&body)["tool_choice"],
            expected
        );
    }
}

// go: internal/translator/tool_choice_policy_test.go::TestTranslateClaudeToOpenAI_ParallelToolPolicy
#[test]
fn test_translate_claude_to_openai_parallel_tool_policy() {
    for (choice, expected_choice, should_disable) in [
        (
            json!({"type":"any","disable_parallel_tool_use":true}),
            json!("required"),
            true,
        ),
        (json!({"type":"auto"}), json!("auto"), false),
        (
            json!({"type":"auto","disable_parallel_tool_use":false}),
            json!("auto"),
            false,
        ),
        (
            json!({"type":"tool","name":"probe","disable_parallel_tool_use":true}),
            json!({"type":"function","function":{"name":"probe"}}),
            true,
        ),
    ] {
        let body = json!({"model":"gpt-5.5","messages":[{"role":"user","content":"hi"}],"tools":[{"name":"probe","input_schema":{"type":"object"}}],"tool_choice":choice});
        let output = translate_claude_to_openai_request(&body);
        assert_eq!(output["tool_choice"], expected_choice);
        if should_disable {
            assert_eq!(output["parallel_tool_calls"], false);
        } else {
            assert!(output.get("parallel_tool_calls").is_none());
        }
    }
}

// go: internal/translator/tool_choice_policy_test.go::TestTranslateClaudeToOpenAI_NoToolChoiceAddsNoPolicy
#[test]
fn test_translate_claude_to_openai_no_tool_choice_adds_no_policy() {
    let body = json!({"model":"gpt-5.5","messages":[{"role":"user","content":"hi"}],"tools":[{"name":"probe","input_schema":{"type":"object"}}]});
    assert!(
        translate_claude_to_openai_request(&body)
            .get("parallel_tool_calls")
            .is_none()
    );
}

// go: internal/translator/request_maxtokens_test.go::TestTranslateClaudeToOpenAIMaxTokens
#[test]
fn test_translate_claude_to_openai_max_tokens() {
    let gpt6 = translate_claude_to_openai_request(
        &json!({"model":"gpt-6.1","max_tokens":2048,"messages":[{"role":"user","content":"hi"}]}),
    );
    assert!(gpt6.get("max_tokens").is_none());
    assert_eq!(gpt6["max_completion_tokens"], 2048);
    let other = translate_claude_to_openai_request(
        &json!({"model":"some-other","max_tokens":128,"messages":[{"role":"user","content":"hi"}]}),
    );
    assert!(other.get("max_completion_tokens").is_none());
    assert_eq!(other["max_tokens"], 128);
}
