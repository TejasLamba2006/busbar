use busbar_translator::shared::{
    dedupe_claude_mcp_tools, dedupe_tools_deepseek,
    dsml::{extract_dsml_tool_calls, strip_dsml},
};
use serde_json::Value;

#[test]
fn deepseek_tool_dedupe_keeps_first_definition_and_scope() {
    let body = br#"{"tools":[{"type":"function","function":{"name":"search","description":"first"}},{"type":"function","function":{"name":"search","description":"second"}}]}"#;
    let encoded = dedupe_tools_deepseek(body, "deepseek-chat");
    let value: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(value["tools"].as_array().unwrap().len(), 1);
    assert_eq!(value["tools"][0]["function"]["description"], "first");
    assert_eq!(dedupe_tools_deepseek(body, "glm-4"), body);
    assert_eq!(
        dedupe_tools_deepseek(b"not-json", "deepseek-chat"),
        b"not-json"
    );
    assert_eq!(
        dedupe_tools_deepseek(br#"{"messages":[]}"#, "deepseek-chat"),
        br#"{"messages":[]}"#
    );
}

#[test]
fn claude_mcp_tool_dedupe_removes_superseded_tools_and_rewrites_references() {
    let body = br#"{"tools":[
        {"name":"WebSearch"},{"name":"WebFetch"},{"name":"mcp__exa__web_search_exa"},
        {"name":"read"}
    ],"messages":[{"role":"user","content":[
        {"type":"tool_result","tool_use_id":"c1","content":[{"type":"tool_reference","tool_name":"WebSearch"}]}
    ]}]}"#;
    let output = dedupe_claude_mcp_tools(body);
    let value: Value = serde_json::from_slice(&output).unwrap();
    let names: Vec<&str> = value["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["mcp__exa__web_search_exa", "read"]);
    assert_eq!(
        value["messages"][0]["content"][0]["content"][0]["text"],
        "[Tool WebSearch is unavailable]"
    );
    assert_eq!(
        dedupe_claude_mcp_tools(br#"{"tools":[{"name":"read"}]}"#),
        br#"{"tools":[{"name":"read"}]}"#
    );
}

#[test]
fn dsml_extracts_each_declared_invocation_and_strips_markup() {
    let text = "Before <｜｜DSML｜｜invoke name=\"read\"><｜｜DSML｜｜parameter name=\"city\">Jakarta</｜｜DSML｜｜parameter></｜｜DSML｜｜invoke> between <｜｜DSML｜｜invoke name=\"read\"><｜｜DSML｜｜parameter name=\"city\">Tokyo</｜｜DSML｜｜parameter></｜｜DSML｜｜invoke> after";
    let (prose, calls) = extract_dsml_tool_calls(text, &["read".into()]);
    assert_eq!(calls.len(), 2);
    assert!(calls[0].arguments.contains("Jakarta"));
    assert!(calls[1].arguments.contains("Tokyo"));
    assert!(!prose.contains("DSML"));
    assert!(prose.contains("Before"));
    assert!(prose.contains("after"));
    assert!(!strip_dsml(text).contains("DSML"));
}

#[test]
fn dsml_extractor_ignores_undeclared_tool_invocation() {
    let text = "<|DSML|invoke name=\"delete\"><|DSML|parameter name=\"id\">1</|DSML|parameter></|DSML|invoke>";
    let (_, calls) = extract_dsml_tool_calls(text, &["read".into()]);
    assert!(calls.is_empty());
}
