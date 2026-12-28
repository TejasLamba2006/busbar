use busbar_translator::{
    responses::responses_to_chat_request, shared::schema::clean_parameters_schema,
};
use serde_json::{Value, json};

#[test]
fn test_responses_to_chat_request_namespace_tools_unpack() {
    let translated = responses_to_chat_request(br#"{"input":"hi","tools":[{"type":"namespace","name":"my_namespace","tools":[{"type":"function","function":{"name":"sub_func_1","parameters":{"type":"object","properties":{"a":{"type":"string"}}}}},{"name":"sub_func_2","parameters":{"type":"object","properties":{"b":{"type":"integer"}}}}]}]}"#).unwrap();
    let body: Value = serde_json::from_slice(&translated.body).unwrap();
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
}

#[test]
fn test_responses_to_chat_request_tolerate_functions_prefix() {
    let translated = responses_to_chat_request(br#"{"input":[{"type":"function_call","call_id":"call_1","name":"functions.my_custom_tool","arguments":"{}"}]}"#).unwrap();
    let body: Value = serde_json::from_slice(&translated.body).unwrap();
    assert_eq!(
        body["messages"][0]["tool_calls"][0]["function"]["name"],
        "my_custom_tool"
    );
}

#[test]
fn test_clean_gemini_schema_encrypted_constraint() {
    let schema =
        json!({"type":"object","properties":{"secret":{"type":"string","encrypted":true}}});
    let cleaned = clean_parameters_schema(&schema);
    assert_eq!(cleaned["properties"]["secret"]["type"], "string");
    assert!(cleaned["properties"]["secret"].get("encrypted").is_none());
}
