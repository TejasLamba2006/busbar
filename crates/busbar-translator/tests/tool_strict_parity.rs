use busbar_translator::claude::translate_claude_to_openai_request;
use serde_json::json;

#[test]
fn test_translate_claude_to_open_ai_tool_strict() {
    for (strict, expected) in [
        (Some(json!(true)), Some(true)),
        (Some(json!(false)), Some(false)),
        (None, None),
        (Some(json!("yes")), None),
    ] {
        let mut tool = json!({"name":"probe","input_schema":{"type":"object","properties":{}}});
        if let Some(strict) = strict {
            tool["strict"] = strict;
        }
        let output = translate_claude_to_openai_request(
            &json!({"model":"gpt-5.5","max_tokens":16,"messages":[{"role":"user","content":"hi"}],"tools":[tool]}),
        );
        let function = &output["tools"][0]["function"];
        assert_eq!(function["name"], "probe");
        assert!(function.get("parameters").is_some());
        match expected {
            Some(expected) => assert_eq!(function["strict"], expected),
            None => assert!(function.get("strict").is_none(), "{function}"),
        }
    }
}
