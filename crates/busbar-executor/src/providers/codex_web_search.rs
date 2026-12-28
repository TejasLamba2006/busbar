use serde_json::{Value, json};

const WEB_SEARCH: &str = "web_search";
const CLAUDE_WEB_SEARCH: &str = "web_search_20250305";
const ADDITIONAL_TOOLS: &str = "additional_tools";
const AUTO_FLAG: &str = "_autoCodexWebSearch";

pub(crate) fn prepare_request(body: &mut Value) -> bool {
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    let tools = object.get("tools").and_then(Value::as_array);
    let prefixed = object
        .get("input")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some(ADDITIONAL_TOOLS))
        .flat_map(|item| {
            item.get("tools")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        });
    let mut has_hosted = tools.into_iter().flatten().any(is_hosted_search)
        || prefixed.into_iter().any(is_hosted_search);

    let inject = object.remove(AUTO_FLAG).and_then(|flag| flag.as_bool()) == Some(true);
    if inject {
        let tools = object
            .entry("tools")
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Some(tools) = tools.as_array_mut()
            && !tools.iter().any(is_hosted_search)
        {
            tools.push(json!({"type":WEB_SEARCH}));
        }
    }

    if let Some(tools) = object.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools.iter_mut() {
            let Some(kind) = tool.get("type").and_then(Value::as_str) else {
                continue;
            };
            if (kind == "function" && function_name(tool) == Some(CLAUDE_WEB_SEARCH))
                || kind == "web_search_20250305"
            {
                *tool = json!({"type":WEB_SEARCH});
            }
        }
    }
    if let Some(choice) = object.get_mut("tool_choice")
        && choice.get("type").and_then(Value::as_str) == Some("function")
        && choice.pointer("/function/name").and_then(Value::as_str) == Some(CLAUDE_WEB_SEARCH)
    {
        *choice = json!({"type":WEB_SEARCH});
    }
    has_hosted |= object
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| tools.iter().any(is_hosted_search));
    if has_hosted {
        lift_prefixed_tools(object);
    }
    has_hosted
}

fn is_hosted_search(tool: &Value) -> bool {
    matches!(
        tool.get("type").and_then(Value::as_str),
        Some(WEB_SEARCH | CLAUDE_WEB_SEARCH)
    ) || (tool.get("type").and_then(Value::as_str) == Some("function")
        && function_name(tool) == Some(CLAUDE_WEB_SEARCH))
}

fn function_name(tool: &Value) -> Option<&str> {
    tool.pointer("/function/name")
        .and_then(Value::as_str)
        .or_else(|| tool.get("name").and_then(Value::as_str))
}

fn lift_prefixed_tools(body: &mut serde_json::Map<String, Value>) {
    let mut merged = body
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut seen = merged.clone();
    let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return;
    };
    let mut has_prefix = false;
    input.retain_mut(|item| {
        if item.get("type").and_then(Value::as_str) != Some(ADDITIONAL_TOOLS) {
            return true;
        }
        has_prefix = true;
        if let Some(tools) = item.get("tools").and_then(Value::as_array) {
            for tool in tools {
                if !seen.contains(tool) {
                    seen.push(tool.clone());
                    merged.push(tool.clone());
                }
            }
        }
        false
    });
    if has_prefix {
        body.insert("tools".into(), Value::Array(merged));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/proxy/executor/codex_web_search_test.go::TestBuildResponsesBody_CodexLiteKeepsHostedWebSearch
    // go: internal/proxy/executor/codex_web_search_test.go::TestBuildResponsesBody_CodexLiteLiftsHostedSearchOutOfPrefix
    // go: internal/proxy/executor/codex_web_search_test.go::TestBuildResponsesBody_CodexLiteKeepsDeveloperMessageWhenLifting
    // go: internal/proxy/executor/codex_web_search_test.go::TestBuildResponsesBody_CodexLiteDoesNotDuplicateTools
    // go: internal/proxy/executor/codex_web_search_test.go::TestBuildResponsesBody_CodexLiteAutoWebSearchFlag
    #[test]
    fn codex_lite_search_lifts_tools_and_preserves_neighbors() {
        let mut body = json!({"instructions":"be brief","tools":[{"type":"function","name":"run"},{"type":"web_search"}],"tool_choice":"none","input":[{"type":"additional_tools","role":"developer","tools":[{"type":"function","name":"run"},{"type":"web_search"}]},{"type":"additional_tools","role":"developer","tools":[{"type":"function","name":"run"}]},{"type":"message","role":"developer","content":[{"type":"input_text","text":"Only answer in French"}]},{"type":"message","role":"user","content":[{"type":"input_text","text":"search"}]}]});
        assert!(prepare_request(&mut body));
        assert!(
            body["input"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["type"] != "additional_tools")
        );
        assert_eq!(body["tools"].as_array().unwrap().len(), 2);
        assert_eq!(body["tools"][1]["type"], "web_search");
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(
            body["input"][0]["content"][0]["text"],
            "Only answer in French"
        );
        assert_eq!(body["tool_choice"], "none");
    }

    // go: internal/proxy/executor/codex_web_search_test.go::TestTranslateCodexClaudeWebSearch
    // go: internal/proxy/executor/codex_web_search_test.go::TestTranslateCodexClaudeWebSearchChoice
    // go: internal/proxy/executor/codex_web_search_test.go::TestBuildResponsesBody_CodexClaudeWebSearchEndToEnd
    #[test]
    fn translates_claude_hosted_search_and_choice() {
        let mut body = json!({"tools":[{"type":"function","name":"run"},{"type":"function","name":"web_search_20250305","parameters":{"type":"object"}}],"tool_choice":{"type":"function","function":{"name":"web_search_20250305"}}});
        assert!(prepare_request(&mut body));
        assert_eq!(body["tools"].as_array().unwrap().len(), 2);
        assert_eq!(body["tools"][1], json!({"type":"web_search"}));
        assert_eq!(body["tool_choice"], json!({"type":"web_search"}));
        let mut untouched =
            json!({"tools":[{"type":"function","name":"run"}],"tool_choice":"required"});
        assert!(!prepare_request(&mut untouched));
        assert_eq!(untouched["tool_choice"], "required");
        assert_eq!(untouched["tools"][0]["name"], "run");
    }

    #[expect(dead_code, reason = "Go hosted-search transformation test remains a Rust parity fixture")]
    fn claude_hosted_search_is_translated_and_lifted_from_lite_prefix() {
        let mut body = json!({
            "input":[
                {"type":"additional_tools","role":"developer","tools":[{"type":"web_search"}]},
                {"type":"message","role":"developer","content":"keep this"},
                {"type":"message","role":"user","content":"search"}
            ],
            "tools":[{"type":"function","name":"web_search_20250305"}],
            "tool_choice":{"type":"function","function":{"name":"web_search_20250305"}}
        });
        prepare_request(&mut body);
        assert_eq!(body["tools"], json!([{"type":"web_search"}]));
        assert_eq!(body["tool_choice"], json!({"type":"web_search"}));
        assert_eq!(body["input"].as_array().unwrap().len(), 2);
        assert_eq!(body["input"][0]["content"], "keep this");
    }

    #[test]
    fn hosted_search_disables_lite_and_keeps_neighboring_developer_input() {
        let mut body = json!({
            "input":[
                {"type":"additional_tools","role":"developer","tools":[{"type":"web_search"}]},
                {"type":"message","role":"developer","content":[{"type":"input_text","text":"Only French"}]}
            ]
        });
        assert!(prepare_request(&mut body));
        assert_eq!(body["tools"][0]["type"], "web_search");
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(
            body["input"][0]["content"],
            json!([{"type":"input_text","text":"Only French"}])
        );
    }

    #[test]
    fn auto_search_marker_is_consumed_and_existing_search_is_not_duplicated() {
        let mut body = json!({"_autoCodexWebSearch":true,"tools":[{"type":"web_search"}]});
        prepare_request(&mut body);
        assert_eq!(body["tools"], json!([{"type":"web_search"}]));
        assert!(body.get(AUTO_FLAG).is_none());
    }
}
