use busbar_translator::shared::{
    cache_write::{
        cache_creation_source, cache_creation_tokens, normalize_responses_context_usage,
    },
    json_repair::{is_valid_json, repair_truncated_json, safe_tool_call_input},
    tool_fit::{MAX_TOOL_NAME_LENGTH, fit_tool_names_for_provider},
};
use serde_json::{Value, json};

#[test]
fn tool_fitting_preserves_short_names_and_restores_long_name_references() {
    let plain = br#"{"model":"gpt-4","tools":[{"function":{"name":"get_weather"}}]}"#;
    let (unchanged, aliases) = fit_tool_names_for_provider(plain, "deepseek");
    assert_eq!(unchanged, plain);
    assert!(aliases.is_empty());

    let long = "mcp__postgres_database__execute_complex_analytical_query_with_transaction";
    let request = json!({
        "messages":[
            {"role":"assistant","tool_calls":[{"function":{"name":long}}]},
            {"role":"tool","name":long}
        ],
        "tools":[{"type":"function","function":{"name":long}}],
        "tool_choice":{"type":"function","function":{"name":long}}
    });
    let (fitted, aliases) = fit_tool_names_for_provider(request.to_string().as_bytes(), "deepseek");
    let fitted: Value = serde_json::from_slice(&fitted).unwrap();
    assert_eq!(aliases.len(), 1);
    let alias = fitted["tools"][0]["function"]["name"].as_str().unwrap();
    assert!(alias.len() <= MAX_TOOL_NAME_LENGTH);
    assert!(alias.ends_with("_1"));
    assert_eq!(
        fitted["messages"][0]["tool_calls"][0]["function"]["name"],
        alias
    );
    assert_eq!(fitted["messages"][1]["name"], alias);
    assert_eq!(fitted["tool_choice"]["function"]["name"], alias);
    assert_eq!(aliases[alias], long);
}

#[test]
fn tool_fitting_handles_collisions_and_responses_history() {
    let long_a = format!(
        "{}variant_alpha_one",
        "mcp__shared_long_server_name__perform_very_important_action_base_"
    );
    let long_b = format!(
        "{}variant_beta_two",
        "mcp__shared_long_server_name__perform_very_important_action_base_"
    );
    let body = json!({"tools":[{"name":long_a},{"name":long_b}]});
    let (encoded, aliases) = fit_tool_names_for_provider(body.to_string().as_bytes(), "deepseek");
    let value: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(aliases.len(), 2);
    let a = value["tools"][0]["name"].as_str().unwrap();
    let b = value["tools"][1]["name"].as_str().unwrap();
    assert_ne!(a, b);
    assert!(a.len() <= MAX_TOOL_NAME_LENGTH && b.len() <= MAX_TOOL_NAME_LENGTH);

    let long = "mcp__responses_server__execute_a_very_long_operation_name_for_history";
    let body = json!({
        "tools":[{"type":"function","name":long}],
        "input":[{"type":"function_call","name":long,"arguments":"{}"}]
    });
    let (encoded, aliases) = fit_tool_names_for_provider(body.to_string().as_bytes(), "deepseek");
    let value: Value = serde_json::from_slice(&encoded).unwrap();
    let name = value["tools"][0]["name"].as_str().unwrap();
    assert_eq!(value["input"][0]["name"], name);
    assert_eq!(aliases[name], long);
}

#[test]
fn strict_provider_tool_names_use_safe_sha256_aliases() {
    let original = "get weather/tools:v2";
    let request = json!({"tools":[{"type":"function","function":{"name":original}}]});
    for provider in ["openai", "azure", "azure-openai", "azure-ai"] {
        let (encoded, aliases) =
            fit_tool_names_for_provider(request.to_string().as_bytes(), provider);
        let value: Value = serde_json::from_slice(&encoded).unwrap();
        let alias = value["tools"][0]["function"]["name"].as_str().unwrap();
        assert!(alias.len() <= 64);
        let hash = alias.rsplit('_').next().unwrap();
        assert_eq!(hash.len(), 12);
        assert!(
            hash.bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
        assert!(
            alias
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        );
        assert_eq!(aliases[alias], original);
    }
}

#[test]
fn cache_write_shapes_fold_once_only_when_excluded_from_input() {
    let shapes = [
        (json!({"cache_creation_input_tokens":5}), Some(5)),
        (
            json!({"input_tokens_details":{"cache_creation_tokens":6}}),
            Some(6),
        ),
        (
            json!({"input_tokens_details":{"cache_write_tokens":7}}),
            Some(7),
        ),
        (json!({"cache_write_tokens":8}), Some(8)),
        (json!({"completion_tokens":10}), None),
    ];
    for (usage, expected) in shapes {
        assert_eq!(cache_creation_tokens(&usage), expected);
    }
    let excluded = json!({"input_tokens":100,"output_tokens":20,"total_tokens":120,"cache_creation_input_tokens":5,"input_tokens_details":{"cache_creation_in_prompt":false}});
    let folded = normalize_responses_context_usage(&excluded);
    assert_eq!(folded["input_tokens"], 105);
    assert_eq!(folded["total_tokens"], 125);
    assert_eq!(
        folded["input_tokens_details"]["cache_creation_in_prompt"],
        true
    );
    assert_eq!(normalize_responses_context_usage(&folded), folded);

    let inclusive = json!({"input_tokens":105,"output_tokens":20,"total_tokens":125,"cache_creation_input_tokens":5,"input_tokens_details":{"cache_creation_in_prompt":true}});
    assert_eq!(normalize_responses_context_usage(&inclusive), inclusive);
    assert_eq!(
        cache_creation_source(&json!({"input_tokens_details":{"cache_creation_tokens":0}}))
            .map(|entry| entry.0),
        Some(0)
    );
}

#[test]
fn truncated_tool_json_repairs_or_falls_back_to_safe_object() {
    let cases = [
        (r#"{"command":"echo hi"}"#, r#"{"command":"echo hi"}"#),
        (r#"{"command":"echo hi""#, r#"{"command":"echo hi"}"#),
        (r#"{"command":"echo hi"#, r#"{"command":"echo hi"}"#),
        (r#"{"a":1,"b": "#, r#"{"a":1,"b":""}"#),
        ("", "{}"),
    ];
    for (input, expected) in cases {
        let repaired = repair_truncated_json(input);
        assert!(is_valid_json(&repaired), "{input:?} -> {repaired:?}");
        assert_eq!(repaired, expected);
    }
    assert_eq!(safe_tool_call_input("not-json"), json!({"raw":"not-json"}));
    assert_eq!(safe_tool_call_input(""), json!({}));
}
