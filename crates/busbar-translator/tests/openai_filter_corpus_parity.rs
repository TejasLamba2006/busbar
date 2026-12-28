use busbar_translator::shared::{
    content_strip::strip_content_types,
    openai_filter::{FilterOptions, filter_openai_format},
};
use serde_json::{Value, json};

#[test]
fn test_filter_to_openai_format() {
    let mut body = json!({"messages":[{"role":"developer","content":"be nice"},{"role":"assistant","content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"hi","signature":"sig","cache_control":{}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"1","content":"ok"}]}],"tools":[],"tool_choice":{"type":"any"},"thinking":{"type":"enabled"}});
    filter_openai_format(&mut body, FilterOptions::default()).unwrap();
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["content"][0]["text"], "hi");
    assert!(body["messages"][1]["content"][0].get("signature").is_none());
    assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
    assert!(body.get("tools").is_none());
    assert_eq!(body["tool_choice"], "required");
    assert!(body.get("thinking").is_some());
}

#[test]
fn test_normalize_tool_choice() {
    for (source, expected) in [
        (
            json!({"type":"function","name":"search"}),
            json!({"type":"function","function":{"name":"search"}}),
        ),
        (
            json!({"type":"tool","name":"search"}),
            json!({"type":"function","function":{"name":"search"}}),
        ),
        (
            json!({"type":"function","function":{"name":"search"}}),
            json!({"type":"function","function":{"name":"search"}}),
        ),
        (json!({"type":"function"}), json!({"type":"function"})),
        (json!({"type":"none"}), json!("none")),
        (json!({"type":"any"}), json!("required")),
    ] {
        let mut body = json!({"messages":[{"role":"user","content":"hi"}],"tool_choice":source});
        filter_openai_format(&mut body, FilterOptions::default()).unwrap();
        assert_eq!(body["tool_choice"], expected);
    }
}

#[test]
fn test_strip_content_types() {
    let mut body = json!({"messages":[
        {"role":"user","content":[{"type":"text","text":"hi"},{"type":"image_url"},{"type":"input_audio"}]},
        {"role":"user","content":"plain"}
    ]});
    assert!(strip_content_types(&mut body, &["image", "audio"]));
    assert_eq!(
        body["messages"][0]["content"],
        json!([{"type":"text","text":"hi"}])
    );
    assert_eq!(body["messages"][1]["content"], "plain");
    let mut emptied = json!({"messages":[{"role":"user","content":[{"type":"image_url"}]}]});
    strip_content_types(&mut emptied, &["image"]);
    assert_eq!(emptied["messages"][0]["content"], "");
}

#[test]
fn test_normalize_tools_omits_empty_description() {
    let mut body = json!({"messages":[{"role":"user","content":"hi"}],"tools":[
        {"name":"read","input_schema":{"type":"object"}},
        {"name":"noop","description":""},
        {"name":"write","description":"does it","input_schema":{"type":"object"}}
    ]});
    filter_openai_format(&mut body, FilterOptions::default()).unwrap();
    assert!(body["tools"][0]["function"].get("description").is_none());
    assert!(body["tools"][1]["function"].get("description").is_none());
    assert_eq!(body["tools"][2]["function"]["description"], "does it");
    assert_eq!(
        body["tools"][1]["function"]["parameters"],
        json!({"type":"object","properties":{}})
    );
}

#[test]
fn test_normalize_tools_function_declarations_omits_empty_description() {
    let mut body = json!({"messages":[{"role":"user","content":"hi"}],"tools":[{"functionDeclarations":[
        {"name":"read"},{"name":"noop","description":""},{"name":"write","description":"read file"}
    ]}]});
    filter_openai_format(&mut body, FilterOptions::default()).unwrap();
    assert_eq!(body["tools"].as_array().unwrap().len(), 3);
    assert!(body["tools"][0]["function"].get("description").is_none());
    assert!(body["tools"][1]["function"].get("description").is_none());
    assert_eq!(body["tools"][2]["function"]["description"], "read file");
}

#[test]
fn openai_filter_source_snapshot_survives_normalization() {
    let source = json!({"messages":[{"role":"developer","content":"policy"}]});
    let before: Value = source.clone();
    let mut body = source.clone();
    filter_openai_format(&mut body, FilterOptions::default()).unwrap();
    assert_eq!(source, before);
}
