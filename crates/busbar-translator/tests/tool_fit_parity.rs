use busbar_translator::shared::tool_fit::{MAX_TOOL_NAME_LENGTH, fit_tool_names_for_provider};
use serde_json::{Value, json};

fn fitted(body: &Value, provider: &str) -> (Value, std::collections::HashMap<String, String>) {
    let (bytes, map) = fit_tool_names_for_provider(body.to_string().as_bytes(), provider);
    (serde_json::from_slice(&bytes).unwrap(), map)
}

#[test]
fn test_fit_tool_names_no_tools() {
    let body = br#"{"model":"gpt-4","messages":[{"role":"user","content":"hello"}]}"#;
    let (output, map) = fit_tool_names_for_provider(body, "deepseek");
    assert_eq!(output, body);
    assert!(map.is_empty());
}

#[test]
fn test_fit_tool_names_tools_under64() {
    let exact = "exactly_64_characters_tool_name_abcdefghijklmnopqrstuvwxyz012345";
    assert_eq!(exact.len(), 64);
    let body = json!({"tools":[{"function":{"name":"get_weather"}},{"function":{"name":exact}}]});
    let (output, map) = fit_tool_names_for_provider(body.to_string().as_bytes(), "deepseek");
    assert!(map.is_empty());
    assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), body);
}

#[test]
fn test_fit_tool_names_single_long_tool() {
    let original = "mcp__github_server__create_or_update_file_contents_with_commit_details_action";
    let body = json!({"tools":[{"type":"function","function":{"name":original}}]});
    let (result, map) = fitted(&body, "deepseek");
    let alias = result["tools"][0]["function"]["name"].as_str().unwrap();
    assert!(alias.len() <= MAX_TOOL_NAME_LENGTH);
    assert!(alias.ends_with("_1"));
    assert_eq!(map[alias], original);
}

#[test]
fn test_fit_tool_names_multiple_colliding_long_tools() {
    let prefix = "mcp__shared_long_server_name__perform_very_important_action_base_";
    let names = [
        format!("{prefix}variant_alpha_one"),
        format!("{prefix}variant_beta_two"),
    ];
    let body = json!({"tools":names.iter().map(|name|json!({"function":{"name":name}})).collect::<Vec<_>>()});
    let (result, map) = fitted(&body, "deepseek");
    let a = result["tools"][0]["function"]["name"].as_str().unwrap();
    let b = result["tools"][1]["function"]["name"].as_str().unwrap();
    assert_ne!(a, b);
    assert!(a.len() <= 64 && b.len() <= 64);
    assert_eq!(map[a], names[0]);
    assert_eq!(map[b], names[1]);
}

#[test]
fn test_fit_tool_names_messages_and_tool_choice() {
    let original = "mcp__postgres_database__execute_complex_analytical_query_with_transaction";
    let body = json!({"messages":[{"role":"assistant","tool_calls":[{"function":{"name":original}}]},{"role":"tool","name":original}],"tools":[{"function":{"name":original}}],"tool_choice":{"function":{"name":original}}});
    let (result, _) = fitted(&body, "deepseek");
    let alias = result["tools"][0]["function"]["name"].as_str().unwrap();
    assert_eq!(
        result["messages"][0]["tool_calls"][0]["function"]["name"],
        alias
    );
    assert_eq!(result["messages"][1]["name"], alias);
    assert_eq!(result["tool_choice"]["function"]["name"], alias);
}

#[test]
fn test_fit_tool_names_claude_format() {
    let original = "mcp__filesystem_server__search_and_replace_text_across_directory_tree";
    let body = json!({"messages":[{"role":"assistant","content":[{"type":"tool_use","name":original}]}],"tools":[{"name":original}],"tool_choice":{"type":"tool","name":original}});
    let (result, _) = fitted(&body, "deepseek");
    let alias = result["tools"][0]["name"].as_str().unwrap();
    assert!(alias.len() <= 64);
    assert_eq!(result.pointer("/messages/0/content/0/name").unwrap(), alias);
    assert_eq!(result["tool_choice"]["name"], alias);
}

#[test]
fn test_restore_tool_names_all_formats() {
    let original = "mcp__server_name__action_detail_something_very_long_indeed_action_12345";
    let alias = "mcp__server_name__action_detail_something_very_long_indeed_act_1";
    let (_, map) = fit_tool_names_for_provider(
        json!({"tools":[{"function":{"name":original}}]})
            .to_string()
            .as_bytes(),
        "deepseek",
    );
    let fitted_name = map
        .iter()
        .find_map(|(key, value)| (value == original).then_some(key.as_str()))
        .unwrap_or(alias);
    let response =
        json!({"choices":[{"message":{"tool_calls":[{"function":{"name":fitted_name}}]}}]});
    let restored =
        serde_json::from_slice::<Value>(&busbar_translator::shared::fingerprint::restore_tool_names(
            &response.to_string().into_bytes(),
            &map,
        ))
        .unwrap();
    assert_eq!(
        restored
            .pointer("/choices/0/message/tool_calls/0/function/name")
            .unwrap(),
        original
    );
}

#[test]
fn test_fit_tool_names_responses_input_stays_consistent() {
    let original = "mcp__server_name__action_detail_something_very_long_indeed_action_12345";
    let body = json!({"tools":[{"type":"function","name":original}],"input":[{"type":"function_call","name":original}]});
    let (result, map) = fitted(&body, "deepseek");
    let alias = result["tools"][0]["name"].as_str().unwrap();
    assert_eq!(result["input"][0]["name"], alias);
    assert_eq!(map[alias], original);
}

#[test]
fn test_restore_tool_names_responses_output_item() {
    let original = "mcp__server_name__action_detail_something_very_long_indeed_action_12345";
    let (request, map) = fitted(&json!({"tools":[{"name":original}]}), "deepseek");
    let alias = request["tools"][0]["name"].as_str().unwrap();
    let response = json!({"output":[{"type":"function_call","name":alias}]});
    let restored = busbar_translator::shared::fingerprint::restore_tool_names(
        &response.to_string().into_bytes(),
        &map,
    );
    assert!(String::from_utf8(restored).unwrap().contains(original));
}

#[test]
fn test_fit_tool_names_exact_boundary() {
    let exact = "mcp__boundary_tool_name_that_is_exactly_sixty_four_characters_xy";
    assert_eq!(exact.len(), 64);
    let (_, map) = fit_tool_names_for_provider(
        json!({"tools":[{"function":{"name":exact}}]})
            .to_string()
            .as_bytes(),
        "deepseek",
    );
    assert!(map.is_empty());
    let (_, map) = fit_tool_names_for_provider(
        json!({"tools":[{"function":{"name":format!("{exact}x")}}]})
            .to_string()
            .as_bytes(),
        "deepseek",
    );
    assert_eq!(map.len(), 1);
}

#[test]
fn test_fit_tool_names_gemini_contents() {
    let original = "mcp__gemini_server__call_a_super_long_function_name_that_exceeds_limits_123";
    let body = json!({"contents":[{"parts":[{"functionCall":{"name":original}}]},{"parts":[{"functionResponse":{"name":original}}]}]});
    let (result, map) = fitted(&body, "deepseek");
    assert_eq!(map.len(), 1);
    assert!(!result.to_string().contains(original));
}

#[test]
fn test_fit_tool_names_gemini_response_only_history() {
    let original = "mcp__gemini_server__call_a_super_long_function_name_that_exceeds_limits_123";
    let body =
        json!({"contents":[{"parts":[{"functionResponse":{"name":original,"response":{}}}]}]});
    let (result, map) = fitted(&body, "deepseek");
    assert_eq!(map.len(), 1);
    assert!(!result.to_string().contains(original));
}

#[test]
fn test_fit_tool_names_legacy_functions() {
    let original = "mcp__legacy_server__call_a_super_long_function_name_that_exceeds_limits_123";
    let (result, map) = fitted(&json!({"functions":[{"name":original}]}), "deepseek");
    assert_eq!(map.len(), 1);
    assert!(!result.to_string().contains(original));
}

// go: internal/translator/tool_fit_test.go::TestFitToolNamesForProvider_OpenAI_SHA256Alias
#[test]
fn test_fit_tool_names_for_provider_openai_sha256_alias() {
    let original = "mcp__github_server__create_or_update_file_contents_with_commit_details_action";
    let body = json!({"tools":[{"type":"function","function":{"name":original}}]});
    let (result, map) = fitted(&body, "openai");
    let alias = result["tools"][0]["function"]["name"].as_str().unwrap();
    assert!(alias.len() <= 64);
    assert!(
        alias
            .rsplit('_')
            .next()
            .is_some_and(|hash| hash.len() == 12)
    );
    assert_eq!(map[alias], original);
}

#[test]
fn test_fit_tool_names_for_provider_azure_variants() {
    let original =
        "mcp__example-observability-prod__trace_top_time_consuming_operations_by_service";
    let expected = fitted(&json!({"tools":[{"function":{"name":original}}]}), "openai").1;
    for provider in ["openai", "azure", "azure-openai", "azure-ai"] {
        assert_eq!(
            fitted(&json!({"tools":[{"function":{"name":original}}]}), provider).1,
            expected
        );
    }
}

#[test]
fn test_uses_tool_name_hash() {
    for provider in [
        "openai",
        "azure",
        "azure-openai",
        "azure-ai",
        "OpenAI",
        " azure ",
    ] {
        assert!(
            fit_tool_names_for_provider(br#"{"tools":[]}"#, provider)
                .1
                .is_empty()
        );
    }
    let name = "mcp.github.get_issue";
    assert_eq!(
        fitted(&json!({"tools":[{"function":{"name":name}}]}), "openai")
            .1
            .len(),
        1
    );
}

#[test]
fn test_fit_tool_names_for_provider_invalid_chars_replaced() {
    for original in [
        "mcp.github.get_issue",
        "mcp/github/get issue",
        "get weather forecast",
        "namespace:action",
    ] {
        let (result, map) = fitted(&json!({"tools":[{"function":{"name":original}}]}), "openai");
        let alias = result["tools"][0]["function"]["name"].as_str().unwrap();
        assert_eq!(map[alias], original);
        assert!(
            alias
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        );
        assert!(!result.to_string().contains(original));
    }
}

#[test]
fn test_fit_tool_names_for_provider_non_hash_provider_keeps_truncation() {
    let long = "mcp__github_server__create_or_update_file_contents_with_commit_details_action";
    let (result, map) = fitted(
        &json!({"tools":[{"function":{"name":long}},{"function":{"name":"mcp.github.get_issue"}}]}),
        "deepseek",
    );
    let fitted_name = result["tools"][0]["function"]["name"].as_str().unwrap();
    assert!(fitted_name.ends_with("_1"));
    assert_eq!(map.len(), 1);
    assert!(result.to_string().contains("mcp.github.get_issue"));
}

#[test]
fn test_fit_tool_names_for_provider_collision_resolution() {
    let shared = "a".repeat(51);
    let names = [
        format!("{shared}_alpha_variant_that_makes_this_name_long_enough"),
        format!("{shared}_beta_variant_that_makes_this_name_long_enough"),
        format!("{shared}_gamma_variant_that_makes_this_name_long_enough"),
    ];
    let (result, map) = fitted(
        &json!({"tools":names.iter().map(|name|json!({"function":{"name":name}})).collect::<Vec<_>>()}),
        "openai",
    );
    assert_eq!(map.len(), 3);
    let aliases: Vec<&str> = result["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        aliases
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        3
    );
    assert!(aliases.iter().all(|alias| alias.len() <= 64));
}

#[test]
fn test_fit_tool_names_for_provider_alias_shadowing_short_name() {
    let long = "mcp__github_server__create_or_update_file_contents_with_commit_details_action";
    let (preferred, _) = fitted(&json!({"tools":[{"function":{"name":long}}]}), "openai");
    let shadow = preferred["tools"][0]["function"]["name"].as_str().unwrap();
    let body = json!({"tools":[{"function":{"name":shadow}},{"function":{"name":long}}]});
    let (result, map) = fitted(&body, "openai");
    let fallback = result["tools"][1]["function"]["name"].as_str().unwrap();
    assert_ne!(fallback, shadow);
    assert!(fallback.len() <= 64);
    assert_eq!(map[fallback], long);
}

#[test]
fn test_fit_tool_names_for_provider_restore_response() {
    let long = "mcp__github_server__create_or_update_file_contents_with_commit_details_action";
    let (_, map) = fitted(&json!({"tools":[{"function":{"name":long}}]}), "openai");
    let alias = map.keys().next().unwrap();
    let restored = busbar_translator::shared::fingerprint::restore_tool_names(
        json!({"choices":[{"delta":{"tool_calls":[{"function":{"name":alias}}]}}]})
            .to_string()
            .as_bytes(),
        &map,
    );
    assert!(String::from_utf8(restored).unwrap().contains(long));
}

#[test]
fn test_fit_tool_names_for_provider_no_tools_unchanged() {
    let body = br#"{"model":"gpt-4","messages":[{"role":"user","content":"hello"}]}"#;
    for provider in ["openai", "azure", "azure-openai", "azure-ai", "deepseek"] {
        let (result, map) = fit_tool_names_for_provider(body, provider);
        assert_eq!(result, body);
        assert!(map.is_empty());
    }
}

#[test]
fn test_fit_tool_names_converse_tool_spec_stays_consistent() {
    let original = "mcp__server_name__action_detail_something_very_long_indeed_action_12345";
    let body =
        json!({"tools":[{"toolSpec":{"name":original,"inputSchema":{"json":{"type":"object"}}}}]});
    let (result, map) = fitted(&body, "deepseek");
    let alias = result["tools"][0]["toolSpec"]["name"].as_str().unwrap();
    assert!(alias.len() <= 64);
    assert!(result["tools"][0]["toolSpec"].get("inputSchema").is_some());
    assert_eq!(map[alias], original);
}

#[test]
fn test_restore_tool_names_converse_tool_use() {
    let original = "mcp__server_name__action_detail_something_very_long_indeed_action_12345";
    let (_, map) = fitted(
        &json!({"tools":[{"toolSpec":{"name":original}}]}),
        "deepseek",
    );
    let alias = map.keys().next().unwrap();
    let response = json!({"output":{"message":{"content":[{"toolUse":{"name":alias}}]}}});
    let output = busbar_translator::shared::fingerprint::restore_tool_names(
        &response.to_string().into_bytes(),
        &map,
    );
    assert!(String::from_utf8(output).unwrap().contains(original));
}

#[test]
fn test_fit_tool_names_converse_tool_spec_round_trips_through_history() {
    let original = "mcp__server_name__action_detail_something_very_long_indeed_action_12345";
    let body = json!({"tools":[{"toolSpec":{"name":original}}],"messages":[{"role":"assistant","content":[{"type":"tool_use","name":original}]}]});
    let (result, map) = fitted(&body, "deepseek");
    let alias = result["tools"][0]["toolSpec"]["name"].as_str().unwrap();
    assert_eq!(result["messages"][0]["content"][0]["name"], alias);
    assert_eq!(map[alias], original);
}
