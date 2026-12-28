use crate::common::*;
use axum::http::Method;
use serde_json::json;

// go: internal/app/idempotency_e2e_test.go::TestIdempotencyKeyDeduplicatesWrites
#[tokio::test]
async fn idempotency_key_deduplicates_writes() {
    let (env, up) = Env::provider().await;
    env.patch_settings(json!({"requireLogin": false}));
    let post = || async {
        env.req(Method::POST, "/v1/chat/completions")
            .json(&json!({"model": "deepseek/deepseek-chat", "messages": [{"role": "user", "content": "hi"}]}))
            .header("Idempotency-Key", "idem-1")
            .send()
            .await
    };
    let first = post().await;
    first.assert_status(200);
    let second = post().await;
    second.assert_status(200);
    assert_eq!(
        up.count(),
        1,
        "the second write was not answered from the stored response"
    );
    assert_eq!(first.text(), second.text());
}

