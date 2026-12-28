use busbar_translator::shared::openai_filter::{FilterError, FilterOptions, filter_openai_format};
use serde_json::{Value, json};

#[test]
fn openai_filter_normalizes_developer_messages_and_content_blocks() {
    let mut body = json!({"messages":[
        {"role":"developer","content":"policy"},
        {"role":"user","content":[{"type":"thinking","thinking":"hidden","signature":"x"},{"type":"text","text":"hello","signature":"x","cache_control":{"type":"ephemeral"}}]},
        {"role":"assistant","content":[{"type":"thinking","thinking":"private"}],"tool_calls":[{"id":"c1"}]},
        {"role":"tool","tool_call_id":"c1","content":"ok"}
    ]});
    assert!(filter_openai_format(&mut body, FilterOptions::default()).unwrap());
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 1);
    assert!(body["messages"][1]["content"][0].get("signature").is_none());
    assert!(
        body["messages"][1]["content"][0]
            .get("cache_control")
            .is_none()
    );
    assert_eq!(
        body["messages"][2]["content"],
        json!([{"type":"text","text":""}])
    );
    assert_eq!(body["messages"][2]["tool_calls"][0]["id"], "c1");
    assert_eq!(body["messages"][3]["content"], "ok");
}

#[test]
fn openai_filter_reports_empty_message_history_and_preserves_tool_schema() {
    let mut empty = json!({"messages":[{"role":"user","content":""}]});
    assert_eq!(
        filter_openai_format(&mut empty, FilterOptions::default()),
        Err(FilterError::NoMessages)
    );

    let mut body = json!({"messages":[{"role":"user","content":"hi"}],"tools":[
        {"name":"lookup","description":"","input_schema":{"type":"object","properties":{}}},
        {"type":"function","function":{"name":"write","description":"","parameters":{"type":"object","properties":{}}}}
    ],"tool_choice":{"type":"tool","name":"lookup"}});
    filter_openai_format(&mut body, FilterOptions::default()).unwrap();
    assert!(body["tools"][0].get("description").is_none());
    assert!(body["tools"][0].get("input_schema").is_none());
    assert!(body["tools"][1]["function"].get("description").is_none());
    assert_eq!(body["tool_choice"]["type"], "function");
    assert_eq!(body["tool_choice"]["function"]["name"], "lookup");
}

#[test]
fn openai_filter_preserves_cache_when_enabled_and_can_flatten_text() {
    let mut body = json!({"messages":[{"role":"user","content":[
        {"type":"text","text":"first"},{"type":"text","text":" second"}
    ]}]});
    filter_openai_format(
        &mut body,
        FilterOptions {
            flatten_content: true,
            ..FilterOptions::default()
        },
    )
    .unwrap();
    assert_eq!(body["messages"][0]["content"], "first second");

    let mut cached = json!({"messages":[{"role":"user","content":[{"type":"text","text":"hello","cache_control":{"type":"ephemeral"}}]}]});
    filter_openai_format(
        &mut cached,
        FilterOptions {
            preserve_cache_control: true,
            ..FilterOptions::default()
        },
    )
    .unwrap();
    assert_eq!(
        cached["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert!(cached.is_object());
}

#[test]
fn openai_filter_does_not_rewrite_unchanged_top_level_dialect_fields() {
    let mut body = json!({"messages":[{"role":"user","content":"hello"}],"reasoning_effort":"high","thinking":{"type":"enabled"}});
    let snapshot: Value = body.clone();
    assert!(!filter_openai_format(&mut body, FilterOptions::default()).unwrap());
    assert_eq!(body, snapshot);
}
