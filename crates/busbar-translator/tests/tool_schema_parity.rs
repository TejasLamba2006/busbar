use busbar_translator::shared::tool_schema::normalize_tool_schemas;
use serde_json::json;

#[test]
fn test_normalize_tool_schemas_for_provider() {
    let tools = vec![
        json!({"type":"function","function":{"name":"lookup","parameters":{"type":"object","properties":{"valid":{"type":"string","pattern":"^[a-z]+$"},"invalid":{"type":"string","pattern":"(?<invalid"}}}}}),
    ];
    let (unchanged, removed) = normalize_tool_schemas("anthropic", &tools);
    assert_eq!(removed, 0);
    assert_eq!(unchanged, tools);
    let (cleaned, removed) = normalize_tool_schemas("openrouter", &tools);
    assert_eq!(removed, 1);
    assert!(
        cleaned[0]
            .pointer("/function/parameters/properties/invalid/pattern")
            .is_none()
    );
    assert_eq!(
        cleaned[0].pointer("/function/parameters/properties/valid/pattern"),
        Some(&json!("^[a-z]+$"))
    );
}

#[test]
fn test_normalize_tool_schemas_for_provider_strips_lookaround() {
    let tools = vec![
        json!({"type":"function","function":{"name":"query_collection","parameters":{"type":"object","properties":{"collection":{"type":"string","pattern":"^(?![0-9])(?=.*[a-z]).*$"},"limit":{"type":"integer","pattern":"^[0-9]+$"}}}}}),
    ];
    let (cleaned, removed) = normalize_tool_schemas("openai", &tools);
    assert_eq!(removed, 1);
    assert!(
        cleaned[0]
            .pointer("/function/parameters/properties/collection/pattern")
            .is_none()
    );
    assert_eq!(
        cleaned[0].pointer("/function/parameters/properties/limit/pattern"),
        Some(&json!("^[0-9]+$"))
    );
}

#[test]
fn test_normalize_tool_schemas_for_provider_strips_agent_isolation() {
    let tools = vec![
        json!({"type":"function","function":{"name":"Agent","parameters":{"type":"object","properties":{"prompt":{"type":"string"},"description":{"type":"string"},"isolation":{"type":"string","enum":["worktree","remote"]}},"required":["prompt","description"]}}}),
    ];
    let (anthropic, removed) = normalize_tool_schemas("anthropic", &tools);
    assert_eq!(removed, 0);
    assert!(
        anthropic[0]
            .pointer("/function/parameters/properties/isolation")
            .is_some()
    );
    let (codex, removed) = normalize_tool_schemas("codex", &tools);
    assert_eq!(removed, 1);
    assert!(
        codex[0]
            .pointer("/function/parameters/properties/isolation")
            .is_none()
    );
    assert!(
        codex[0]
            .pointer("/function/parameters/properties/prompt")
            .is_some()
    );
    assert!(
        codex[0]
            .pointer("/function/parameters/properties/description")
            .is_some()
    );
}

#[test]
fn test_normalize_tool_schemas_strips_unique_items_on_responses_shape() {
    let tools = vec![
        json!({"type":"function","name":"tag","parameters":{"type":"object","properties":{"tags":{"type":"array","uniqueItems":true,"items":{"type":"string"}},"matrix":{"type":"array","items":{"type":"array","uniqueItems":true,"items":{"type":"number"}}},"mode":{"type":"string","default":"fast","enum":["fast","slow"]}},"required":["tags"]}}),
    ];
    let (cleaned, removed) = normalize_tool_schemas("codex", &tools);
    assert_eq!(removed, 2);
    assert!(
        cleaned[0]
            .pointer("/parameters/properties/tags/uniqueItems")
            .is_none()
    );
    assert!(
        cleaned[0]
            .pointer("/parameters/properties/matrix/items/uniqueItems")
            .is_none()
    );
    assert_eq!(
        cleaned[0].pointer("/parameters/properties/mode/default"),
        Some(&json!("fast"))
    );
    assert!(
        cleaned[0]
            .pointer("/parameters/properties/mode/enum")
            .is_some()
    );
}

#[test]
fn test_normalize_tool_schemas_leaves_clean_responses_shape_alone() {
    let tools = vec![
        json!({"type":"function","name":"lookup","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}),
    ];
    let (cleaned, removed) = normalize_tool_schemas("codex", &tools);
    assert_eq!(removed, 0);
    assert_eq!(cleaned, tools);
}

#[test]
fn test_normalize_tool_schemas_chat_shape_unchanged_by_unique_items_strip() {
    let tools = vec![
        json!({"type":"function","function":{"name":"lookup","parameters":{"type":"object","properties":{"tags":{"type":"array","uniqueItems":true,"items":{"type":"string"}}}}}}),
    ];
    let (cleaned, removed) = normalize_tool_schemas("codex", &tools);
    assert_eq!(removed, 0);
    assert!(
        cleaned[0]
            .pointer("/function/parameters/properties/tags/uniqueItems")
            .is_some()
    );
}
