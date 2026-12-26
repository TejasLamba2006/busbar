#[path = "it/common.rs"]
mod common;

use common::Env;
use serde_json::json;

fn padded_request() -> serde_json::Value {
    json!({
        "model":"deepseek/deepseek-chat",
        "stream":false,
        "messages":[
            {"role":"system","content":"You are helpful.  \n"},
            {"role":"user","content":"first ask   \n\n\n\nhi\n\n\n\n"},
            {"role":"assistant","content":"```python\nx=1   \n\n\n\n\nkeep   \n```\nreply"},
            {"role":"system","content":"You are helpful."},
            {"role":"user","content":"second ask"}
        ]
    })
}

fn contents(body: &serde_json::Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .map(|message| message["content"].as_str().unwrap_or_default().to_owned())
        .collect()
}

// go: internal/integration/safe_cleanup_test.go::TestChatWithoutSafeCleanupForwardsPaddingIntact
#[tokio::test]
async fn chat_without_safe_cleanup_forwards_padding_intact() {
    let (env, upstream) = Env::provider().await;
    let response = env.post("/v1/chat/completions", &padded_request()).await;
    response.assert_status(200);
    let forwarded = upstream.last().json();
    let messages = contents(&forwarded);
    assert_eq!(messages.len(), 5);
    assert_eq!(messages[1], "first ask   \n\n\n\nhi\n\n\n\n");
    assert_eq!(messages[0], "You are helpful.  \n");
    assert_eq!(messages[3], "You are helpful.");
}

// go: internal/integration/safe_cleanup_test.go::TestChatWithSafeCleanupFoldsPaddingAndDeduplicates
#[tokio::test]
async fn chat_with_safe_cleanup_folds_padding_and_deduplicates() {
    let (mut env, upstream) = Env::provider().await;
    env.enable_safe_cleanup();
    let response = env.post("/v1/chat/completions", &padded_request()).await;
    response.assert_status(200);
    let messages = contents(&upstream.last().json());
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[1], "first ask\n\nhi\n\n");
    assert_eq!(
        messages[2],
        "```python\nx=1   \n\n\n\n\nkeep   \n```\nreply"
    );
    assert!(response.text().contains("upstream reply"));
}
