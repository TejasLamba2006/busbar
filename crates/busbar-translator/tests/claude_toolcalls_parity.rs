use busbar_translator::claude::{prepare_claude_request, translate_claude_to_openai_request};
use serde_json::{Value, json};

fn tool_use_names(body: &Value) -> Vec<&str> {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "tool_use")
        .filter_map(|block| block["name"].as_str())
        .collect()
}

#[test]
fn test_drop_argumentless_tool_calls_drops_call_and_its_result() {
    let body = json!({"model":"m","max_tokens":16,"messages":[
        {"role":"user","content":[{"type":"text","text":"list /tmp"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls /tmp"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"a b c"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"missing required parameter"}]},
        {"role":"user","content":[{"type":"text","text":"try again"}]}
    ]});
    let output = prepare_claude_request(&body);
    assert_eq!(tool_use_names(&output), vec!["Bash"]);
    assert!(!output.to_string().contains("t2"));
    assert!(output.to_string().contains("t1"));
}

#[test]
fn test_drop_argumentless_tool_calls_leaves_argless_tools_alone() {
    let body = json!({"model":"m","max_tokens":16,"messages":[
        {"role":"user","content":[{"type":"text","text":"what is next?"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"TodoRead","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"[]"}]}
    ]});
    assert_eq!(prepare_claude_request(&body), body);
}

#[test]
fn test_drop_argumentless_tool_calls_no_change_keeps_body() {
    let body =
        json!({"model":"m","messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]});
    assert_eq!(prepare_claude_request(&body), body);
}

// go: internal/translator/argumentless_tool_calls_test.go::TestTranslateClaudeToOpenAI_DropsArgumentlessCall
#[test]
fn test_translate_claude_to_openai_drops_argumentless_call() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":[{"type":"text","text":"list /tmp"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls /tmp"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"a b c"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"missing required parameter"}]}
    ]});
    let output = translate_claude_to_openai_request(&body);
    assert!(!output.to_string().contains("missing required parameter"));
}

#[test]
fn test_sanitize_claude_passthrough_drops_argumentless_tool_use() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":[{"type":"text","text":"list /tmp"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls /tmp"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"a b c"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"missing required parameter"}]}
    ]});
    let output = prepare_claude_request(&body);
    assert_eq!(tool_use_names(&output), vec!["Bash"]);
    assert!(!output.to_string().contains("t2"));
}

// go: internal/translator/inline_tools_convert_test.go::TestTranslateClaudeToOpenAI_ReplaysToolAddition
#[test]
fn test_translate_claude_to_openai_replays_tool_addition() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":"one"},
        {"role":"assistant","content":[{"type":"tool_addition","tool":{"type":"tool_definition","name":"Bash","description":"run","input_schema":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}}]},
        {"role":"user","content":"two"}
    ],"tools":[{"name":"Bash","description":"stub","input_schema":{"type":"object","properties":{}}}]});
    let output = translate_claude_to_openai_request(&body);
    let function = output["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool.pointer("/function/name").and_then(Value::as_str) == Some("Bash"))
        .and_then(|tool| tool.get("function"))
        .unwrap();
    assert!(function.pointer("/parameters/properties/command").is_some());
    assert!(!output.to_string().contains("tool_addition"));
}

// go: internal/translator/inline_tools_convert_test.go::TestTranslateClaudeToOpenAI_AppliesToolRemoval
#[test]
fn test_translate_claude_to_openai_applies_tool_removal() {
    let body = json!({"model":"m","messages":[
        {"role":"user","content":"one"},
        {"role":"assistant","content":[{"type":"tool_removal","name":"Bash"}]},
        {"role":"user","content":"two"}
    ],"tools":[{"name":"Bash","input_schema":{"type":"object","properties":{}}},{"name":"Read","input_schema":{"type":"object","properties":{}}}]});
    let output = translate_claude_to_openai_request(&body);
    assert!(!output["tools"].to_string().contains("Bash"));
    assert!(output["tools"].to_string().contains("Read"));
}

#[test]
fn test_apply_inline_tool_edits_no_change_keeps_body() {
    let body = json!({"model":"m","messages":[{"role":"user","content":"hi"}]});
    assert_eq!(prepare_claude_request(&body), body);
}
