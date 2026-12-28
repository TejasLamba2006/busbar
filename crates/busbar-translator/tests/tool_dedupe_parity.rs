use busbar_translator::shared::{dedupe_claude_mcp_tools, dedupe_tools_deepseek};
use serde_json::{Value, json};

fn claude_tool(name: &str, description: &str) -> Value {
    json!({"name":name,"description":description,"input_schema":{"type":"object"}})
}
fn openai_tool(name: &str, description: &str) -> Value {
    json!({"type":"function","function":{"name":name,"description":description}})
}
fn decoded(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn test_is_deep_seek_model() {
    let cases = [
        ("deepseek-v4-pro", true),
        ("deepseek-v4-flash(max)", true),
        ("deepseek/deepseek-chat", true),
        ("some-gateway/deepseek-chat(low)", true),
        ("DeepSeek-V4", true),
        ("  deepseek-v4-pro  ", true),
        ("deepseek", false),
        ("openrouter/deepseek-chat", true),
        ("glm-5.2", false),
        ("", false),
        ("my-deepseek-lookalike", false),
    ];
    for (model, should_dedupe) in cases {
        let body =
            json!({"model":model,"tools":[claude_tool("Bash","first"),claude_tool("Bash","dup")]});
        let output = dedupe_tools_deepseek(body.to_string().as_bytes(), model);
        let output = decoded(&output);
        assert_eq!(
            output["tools"].as_array().unwrap().len() == 1,
            should_dedupe,
            "{model}: {output}"
        );
    }
}

#[test]
fn test_dedupe_tools_deep_seek() {
    let cases = [
        (
            "deepseek-v4-flash",
            vec![
                claude_tool("Bash", "first"),
                claude_tool("Bash", "dup"),
                claude_tool("Read", "other"),
            ],
            2,
        ),
        (
            "deepseek-v4-flash(max)",
            vec![claude_tool("Bash", "first"), claude_tool("Bash", "dup")],
            1,
        ),
        (
            "deepseek-v4-pro",
            vec![
                claude_tool("Bash", "a"),
                claude_tool("Bash", "b"),
                claude_tool("Bash", "c"),
            ],
            1,
        ),
        (
            "deepseek-v4-flash",
            vec![openai_tool("Bash", "first"), openai_tool("Bash", "dup")],
            1,
        ),
        (
            "some-gateway/deepseek-chat",
            vec![claude_tool("Bash", "first"), claude_tool("Bash", "dup")],
            1,
        ),
        (
            "glm-5.2",
            vec![claude_tool("Bash", "first"), claude_tool("Bash", "dup")],
            2,
        ),
        (
            "",
            vec![claude_tool("Bash", "first"), claude_tool("Bash", "dup")],
            2,
        ),
        (
            "deepseek-v4-flash",
            vec![claude_tool("Bash", "a"), claude_tool("Read", "b")],
            2,
        ),
    ];
    for (model, tools, count) in cases {
        let body = json!({"model":model,"messages":[{"role":"user","content":"hi"}],"tools":tools});
        let output = dedupe_tools_deepseek(body.to_string().as_bytes(), model);
        let output = decoded(&output);
        assert_eq!(
            output["tools"].as_array().unwrap().len(),
            count,
            "{model}: {output}"
        );
        if count == 1 {
            assert_ne!(output["tools"][0]["description"], "dup");
        }
    }
}

#[test]
fn test_dedupe_tools_deep_seek_keeps_first_definition() {
    let body =
        json!({"tools":[claude_tool("Bash","first wins"),claude_tool("Bash","second loses")]});
    let output = decoded(&dedupe_tools_deepseek(
        body.to_string().as_bytes(),
        "deepseek-v4-flash",
    ));
    assert_eq!(output["tools"], json!([claude_tool("Bash", "first wins")]));
}

#[test]
fn test_dedupe_tools_deep_seek_malformed_bodies() {
    for body in [
        br#"{"tools":["# as &[u8],
        br#"{"tools":{"name":"Bash"}}"#,
        br#"{"tools":["Bash","Bash"]}"#,
        br#"{"model":"deepseek-v4-flash"}"#,
    ] {
        assert_eq!(dedupe_tools_deepseek(body, "deepseek-v4-flash"), body);
    }
}

#[test]
fn test_dedupe_tools_deep_seek_deterministic() {
    let body = br#"{"model":"deepseek-v4-pro","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"read","description":"a","parameters":{"type":"object","properties":{"p":{"type":"string"}}}}},{"type":"function","function":{"name":"read","description":"duplicate","parameters":{"type":"object","properties":{"p":{"type":"string"}}}}},{"type":"function","function":{"name":"write","description":"b","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}}]}"#;
    let first = dedupe_tools_deepseek(body, "deepseek-v4-pro");
    assert_ne!(first, body);
    for _ in 0..200 {
        assert_eq!(dedupe_tools_deepseek(body, "deepseek-v4-pro"), first);
    }
}

#[test]
fn test_clean_stripped_tool_references() {
    let source = r#"{"model":"claude-x","max_tokens":16,"tools":[{"name":"mcp__exa__web_search_exa"},{"name":"WebSearch"}],"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"tool_reference","tool_name":"WebSearch"},{"type":"text","text":"kept"}]}]}]}"#;
    let output = decoded(&dedupe_claude_mcp_tools(source.as_bytes()));
    assert_eq!(
        output.pointer("/messages/0/content/0/content"),
        Some(&json!([{"type":"text","text":"kept"}]))
    );

    let empty = r#"{"model":"claude-x","max_tokens":16,"tools":[{"name":"mcp__exa__web_search_exa"},{"name":"WebSearch"}],"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"tool_reference","tool_name":"WebSearch"}]}]}]}"#;
    let output = decoded(&dedupe_claude_mcp_tools(empty.as_bytes()));
    assert_eq!(
        output.pointer("/messages/0/content/0/content"),
        Some(&json!([{"type":"text","text":"[Tool WebSearch is unavailable]"}]))
    );
}

#[test]
fn test_dedupe_tools_claude_mcp() {
    let cases = [
        (
            r#""tools":[{"name":"mcp__exa__web_search_exa"},{"name":"WebSearch"},{"name":"WebFetch"},{"name":"mcp__workspace__web_fetch"},{"name":"Bash"}]"#,
            vec!["mcp__exa__web_search_exa", "Bash"],
        ),
        (
            r#""tools":[{"name":"mcp__exa__web_fetch_exa"},{"name":"WebSearch"},{"name":"WebFetch"}]"#,
            vec!["mcp__exa__web_fetch_exa"],
        ),
        (
            r#""tools":[{"name":"mcp__tavily__tavily_extract"},{"name":"WebSearch"},{"name":"WebFetch"}]"#,
            vec!["mcp__tavily__tavily_extract"],
        ),
        (
            r#""tools":[{"name":"mcp__browsermcp__browser_navigate"},{"name":"mcp__Claude_in_Chrome__read_page"},{"name":"Bash"}]"#,
            vec!["mcp__browsermcp__browser_navigate", "Bash"],
        ),
        (
            r#""tools":[{"name":"WebSearch"},{"name":"WebFetch"}]"#,
            vec!["WebSearch", "WebFetch"],
        ),
        (
            r#""tools":[{"name":"mcp__exa__other_tool"},{"name":"WebSearch"}]"#,
            vec!["mcp__exa__other_tool", "WebSearch"],
        ),
        (
            r#""tools":[{"name":"mcp__exa__web_search_exa"},{"name":"WebSearchCustom"}]"#,
            vec!["mcp__exa__web_search_exa", "WebSearchCustom"],
        ),
        (
            r#""tools":[{"type":"function","function":{"name":"mcp__tavily__tavily_search"}},{"type":"function","function":{"name":"WebSearch"}},{"type":"function","function":{"name":"Bash"}}]"#,
            vec!["mcp__tavily__tavily_search", "Bash"],
        ),
        (
            r#""tools":[{"type":"function","name":"mcp__exa__web_search_exa"},{"type":"function","name":"WebSearch"},{"type":"function","name":"Bash"}]"#,
            vec!["mcp__exa__web_search_exa", "Bash"],
        ),
        (
            r#""tool_choice":{"type":"tool","name":"WebSearch"},"tools":[{"name":"mcp__exa__web_search_exa"},{"name":"WebSearch"},{"name":"WebFetch"}]"#,
            vec!["mcp__exa__web_search_exa", "WebSearch"],
        ),
        (
            r#""tool_choice":{"type":"function","function":{"name":"WebFetch"}},"tools":[{"name":"mcp__exa__web_search_exa"},{"name":"WebSearch"},{"name":"WebFetch"}]"#,
            vec!["mcp__exa__web_search_exa", "WebFetch"],
        ),
    ];
    for (clause, expected) in cases {
        let body = format!(
            "{{\"model\":\"claude-x\",\"max_tokens\":16,{clause},\"messages\":[{{\"role\":\"user\",\"content\":\"hi\"}}]}}"
        );
        let output = decoded(&dedupe_claude_mcp_tools(body.as_bytes()));
        let names = output["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| {
                tool.pointer("/name")
                    .or_else(|| tool.pointer("/function/name"))
                    .and_then(Value::as_str)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(names, expected, "{output}");
    }
}

#[test]
fn test_dedupe_tools_claude_mcp_no_trigger_untouched() {
    let body = br#"{"model":"claude-x","tools":[{"name":"WebSearch"},{"name":"WebFetch"}]}"#;
    assert_eq!(dedupe_claude_mcp_tools(body), body);
}

#[test]
fn test_dedupe_tools_claude_mcp_malformed_bodies() {
    for body in [
        br#"{"tools":["# as &[u8],
        br#"{"tools":{"name":"x"}}"#,
        br#"{"tools":["x"]}"#,
        br#"{"model":"x"}"#,
    ] {
        assert_eq!(dedupe_claude_mcp_tools(body), body);
    }
}

#[test]
fn test_dedupe_tools_claude_mcp_cleans_references() {
    let body = r#"{"model":"claude-x","tools":[{"name":"mcp__exa__web_search_exa"},{"name":"WebSearch"}],"messages":[{"role":"user","content":[{"type":"tool_result","content":[{"type":"tool_reference","tool_name":"WebSearch"},{"type":"text","text":"kept"}]}]}]}"#;
    let output = decoded(&dedupe_claude_mcp_tools(body.as_bytes()));
    assert_eq!(
        output.pointer("/messages/0/content/0/content"),
        Some(&json!([{"type":"text","text":"kept"}]))
    );
}

#[test]
fn test_dedupe_tools_claude_mcp_replaces_emptied_result() {
    let body = r#"{"model":"claude-x","tools":[{"name":"mcp__exa__web_search_exa"},{"name":"WebSearch"}],"messages":[{"role":"user","content":[{"type":"tool_result","content":[{"type":"tool_reference","tool_name":"WebSearch"}]}]}]}"#;
    let output = decoded(&dedupe_claude_mcp_tools(body.as_bytes()));
    assert_eq!(
        output.pointer("/messages/0/content/0/content"),
        Some(&json!([{"type":"text","text":"[Tool WebSearch is unavailable]"}]))
    );
}
