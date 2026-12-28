use super::*;
use crate::prompts::inject_system_prompt;

fn parse(body: &str) -> Value {
    serde_json::from_str(body).expect("fixture json")
}

/// Injects into a parsed body; returns the (possibly modified) body and whether it changed.
fn inject(body: &str, prompt: &str) -> (Value, bool) {
    let mut v = parse(body);
    let did = inject_system_prompt(&mut v, prompt);
    (v, did)
}

fn response_texts(item: &Value) -> Vec<String> {
    item["content"]
        .as_array()
        .unwrap_or_else(|| panic!("input item content is not a block array: {item}"))
        .iter()
        .map(|b| {
            assert_eq!(b["type"], "input_text", "content block type");
            b["text"].as_str().unwrap_or("").to_owned()
        })
        .collect()
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_InvalidJSON
#[test]
fn invalid_json() {
    assert!(serde_json::from_str::<Value>("{invalid").is_err());
    let mut not_object = Value::String("{invalid".into());
    assert!(!inject_system_prompt(&mut not_object, "prompt"));
    assert_eq!(not_object, "{invalid");
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_NoRelevantKeys
#[test]
fn no_relevant_keys() {
    let (out, did) = inject("{}", "prompt");
    assert!(!did);
    assert_eq!(out, json!({}));
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_MessagesAndInputBothMissing
#[test]
fn messages_and_input_both_missing() {
    let (out, did) = inject(r#"{"model":"gpt-4"}"#, "prompt");
    assert!(!did);
    assert_eq!(out, json!({"model":"gpt-4"}));
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_InstructionsNonEmpty
#[test]
fn instructions_non_empty() {
    let (out, did) = inject(
        r#"{"instructions":"original instructions"}"#,
        "custom prompt",
    );
    assert!(did);
    assert_eq!(
        out["instructions"],
        "original instructions\n\ncustom prompt"
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_InstructionsEmpty
#[test]
fn instructions_empty() {
    let (out, did) = inject(r#"{"instructions":""}"#, "new prompt");
    assert!(did);
    assert_eq!(out["instructions"], "new prompt");
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_InstructionsKeyPrecedesMessages
#[test]
fn instructions_key_precedes_messages() {
    let (out, did) = inject(
        r#"{"instructions":"old","messages":[{"role":"system","content":"sys"}]}"#,
        "prompt",
    );
    assert!(did);
    assert!(
        out["instructions"]
            .as_str()
            .expect("instructions")
            .contains("prompt")
    );
    assert_eq!(
        out["messages"][0]["content"], "sys",
        "messages must be unchanged"
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_SystemRoleAppend
#[test]
fn system_role_append() {
    let (out, did) = inject(
        r#"{"messages":[{"role":"system","content":"original system message"}]}"#,
        "extra instructions",
    );
    assert!(did);
    assert_eq!(
        out["messages"][0]["content"],
        "original system message\n\nextra instructions"
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_DeveloperRoleAppend
#[test]
fn developer_role_append() {
    let (out, did) = inject(
        r#"{"messages":[{"role":"developer","content":"original dev message"}]}"#,
        "extra instructions",
    );
    assert!(did);
    assert_eq!(
        out["messages"][0]["content"],
        "original dev message\n\nextra instructions"
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_SystemRoleEmptyContent
#[test]
fn system_role_empty_content() {
    let (out, did) = inject(
        r#"{"messages":[{"role":"system","content":""}]}"#,
        "replacement prompt",
    );
    assert!(did);
    assert_eq!(out["messages"][0]["content"], "replacement prompt");
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_SystemRoleArrayContentIsPreserved
#[test]
fn system_role_array_content_is_preserved() {
    let (out, did) = inject(
        r#"{"messages":[{"role":"system","content":[{"type":"text","text":"original instructions"},{"type":"text","text":"second block"}]}]}"#,
        "extra instructions",
    );
    assert!(did);
    let blocks = out["messages"][0]["content"]
        .as_array()
        .expect("content is no longer a block array");
    assert_eq!(blocks.len(), 3, "two original plus the prompt");
    assert_eq!(blocks[0]["text"], "original instructions");
    assert_eq!(blocks[1]["text"], "second block");
    assert_eq!(
        (&blocks[2]["text"], &blocks[2]["type"]),
        (&json!("extra instructions"), &json!("text"))
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_SystemRoleArrayContentAlreadyCarries
#[test]
fn system_role_array_content_already_carries() {
    let prompt = "extra instructions";
    let (out, did) = inject(
        r#"{"messages":[{"role":"system","content":[{"type":"text","text":"has extra instructions inside"}]}]}"#,
        prompt,
    );
    assert!(did, "a substring of a block is not its own segment");
    assert_eq!(
        out["messages"][0]["content"].as_array().map(Vec::len),
        Some(2)
    );
    let (_, did) = inject(
        r#"{"messages":[{"role":"system","content":[{"type":"text","text":"extra instructions"}]}]}"#,
        prompt,
    );
    assert!(!did, "a block that IS the prompt");
    let (_, did) = inject(
        r#"{"messages":[{"role":"system","content":[{"type":"text","text":"head\n\nextra instructions"}]}]}"#,
        prompt,
    );
    assert!(!did, "a block ending with the prompt as its own segment");
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_SystemRoleArrayContentStringElement
#[test]
fn system_role_array_content_string_element() {
    let (out, did) = inject(
        r#"{"messages":[{"role":"system","content":["plain string holding extra instructions"]}]}"#,
        "extra instructions",
    );
    assert!(
        did,
        "a substring of the string element is not its own segment"
    );
    assert_eq!(
        out["messages"][0]["content"].as_array().map(Vec::len),
        Some(2)
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_SystemRoleContentNotString
#[test]
fn system_role_content_not_string() {
    let (out, did) = inject(
        r#"{"messages":[{"role":"system","content":123}]}"#,
        "fallback prompt",
    );
    assert!(did);
    assert_eq!(out["messages"][0]["content"], "fallback prompt");
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_NoSystemRoleInsertAtZero
#[test]
fn no_system_role_insert_at_zero() {
    let (out, did) = inject(
        r#"{"messages":[{"role":"user","content":"hello"}]}"#,
        "new system prompt",
    );
    assert!(did);
    let msgs = out["messages"].as_array().expect("messages");
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["role"], "system");
    assert_eq!(msgs[0]["content"], "new system prompt");
    assert_eq!(msgs[1]["content"], "hello");
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_ResponsesAppendsToDeveloperItem
#[test]
fn responses_appends_to_developer_item() {
    let (out, did) = inject(
        r#"{"input":[{"type":"message","role":"developer","content":[{"type":"input_text","text":"original"}]}]}"#,
        "system prompt",
    );
    assert!(did);
    assert!(out.get("messages").is_none(), "unexpected messages key");
    assert_eq!(
        response_texts(&out["input"][0]),
        ["original", "system prompt"]
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_ResponsesWidensStringContent
#[test]
fn responses_widens_string_content() {
    let (out, did) = inject(
        r#"{"input":[{"type":"message","role":"system","content":"original"}]}"#,
        "system prompt",
    );
    assert!(did);
    assert_eq!(
        response_texts(&out["input"][0]),
        ["original", "system prompt"]
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestInjectSystemPrompt_ResponsesInsertsMessageItem
#[test]
fn responses_inserts_message_item() {
    let (out, did) = inject(
        r#"{"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}]}"#,
        "new prompt",
    );
    assert!(did);
    let items = out["input"].as_array().expect("input");
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[0]["type"], "message",
        "a bare Chat turn is rejected by Codex (#307)"
    );
    assert_eq!(items[0]["role"], "system");
    assert_eq!(response_texts(&items[0]), ["new prompt"]);
}
