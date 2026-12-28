use busbar_translator::shared::schema::{clean_parameters_schema, sanitize_openai_tools};
use serde_json::{Value, json};

#[test]
fn test_clean_parameters_schema_strips_next_js_unsupported_keywords() {
    let input = json!({
        "type":"object","properties":{
            "tags":{"type":"array","uniqueItems":true,"items":{"type":"string"}},
            "ratio":{"type":"number","multipleOf":0.5},
            "nested":{"type":"object","contains":{"type":"string"}},
            "freeform":{"unevaluatedProperties":true},"opts":{}
        }
    });
    let output = clean_parameters_schema(&input);
    let text = output.to_string();
    for keyword in [
        "uniqueItems",
        "multipleOf",
        "contains",
        "unevaluatedProperties",
        "unevaluatedItems",
        "contentSchema",
    ] {
        assert!(!text.contains(keyword), "{keyword} leaked: {text}");
    }
    assert_eq!(output["properties"]["opts"]["type"], "object");
    assert!(output["properties"]["opts"]["properties"].is_object());
}

#[test]
fn test_sanitize_open_ai_tools() {
    let body = json!({"tools":[{"type":"function","function":{"name":"do_thing","parameters":{"type":"object","properties":{"tags":{"type":"array","uniqueItems":true,"items":{"type":"string"}},"opts":{}}}}}]});
    let output: Value =
        serde_json::from_slice(&sanitize_openai_tools(body.to_string().as_bytes()).unwrap())
            .unwrap();
    let text = output.to_string();
    assert!(!text.contains("uniqueItems"), "{text}");
    assert_ne!(
        output.pointer("/tools/0/function/parameters/properties/opts"),
        Some(&json!({}))
    );
}

#[test]
fn test_sanitize_open_ai_tools_no_tools_unchanged() {
    let body = br#"{"model":"gemini-3.5-flash","messages":[{"role":"user","content":"hi"}]}"#;
    let output = sanitize_openai_tools(body).unwrap();
    assert_eq!(output, body);
}

#[test]
fn test_clean_parameters_schema_required_properties_validation() {
    let input = json!({"type":"object","properties":{"path":{"type":"string"},"format":{"type":"string"}},"required":["path","format","undefined_field","another_ghost"]});
    let output = clean_parameters_schema(&input);
    assert_eq!(output["required"], json!(["path", "format"]));
    assert!(output["properties"]["format"].is_object());
}

#[test]
fn test_clean_parameters_schema_nested_required_validation() {
    let input = json!({"type":"object","properties":{"options":{"type":"object","properties":{"enabled":{"type":"boolean"}},"required":["enabled","missing_sub_prop"]}},"required":["options"]});
    let output = clean_parameters_schema(&input);
    assert_eq!(output["required"], json!(["options"]));
    assert_eq!(
        output["properties"]["options"]["required"],
        json!(["enabled"])
    );
}
