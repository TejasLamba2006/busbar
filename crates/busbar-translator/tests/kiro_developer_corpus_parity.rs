use busbar_translator::gemini::kiro::{KiroTranslateOptions, openai_to_kiro};
use serde_json::{Value, json};

fn options() -> KiroTranslateOptions {
    KiroTranslateOptions {
        model: "claude-sonnet-4.5".into(),
        profile_arn: String::new(),
        content_prefix: String::new(),
    }
}

fn current_content(request: Value) -> (Value, String) {
    let output = openai_to_kiro(&request, &options()).unwrap();
    let content = output
        .pointer("/conversationState/currentMessage/userInputMessage/content")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    (output, content)
}

#[test]
fn test_open_ai_to_kiro_developer_becomes_instructions_in_user_turn() {
    let (merged, content) = current_content(json!({"messages":[
        {"role":"developer","content":"Always reply in JSON."},
        {"role":"user","content":"hello"}
    ]}));
    assert_eq!(merged["conversationState"]["history"], json!([]));
    assert!(content.contains("<instructions>\nAlways reply in JSON.\n</instructions>"));
    assert!(content.contains("hello"));

    let (_, content) = current_content(json!({"messages":[
        {"role":"developer","content":"Only developer guidance."}
    ]}));
    assert!(content.contains("<instructions>\nOnly developer guidance.\n</instructions>"));

    let (history, current) = current_content(json!({"messages":[
        {"role":"developer","content":"Keep concise."},
        {"role":"user","content":"first"},
        {"role":"assistant","content":"ans1"},
        {"role":"user","content":"second"}
    ]}));
    let turns = history["conversationState"]["history"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    let first = turns[0]
        .pointer("/userInputMessage/content")
        .and_then(Value::as_str)
        .unwrap();
    assert!(first.contains("<instructions>\nKeep concise.\n</instructions>"));
    assert!(first.contains("first"));
    assert!(turns[1].get("assistantResponseMessage").is_some());
    assert!(current.contains("second"));
}
