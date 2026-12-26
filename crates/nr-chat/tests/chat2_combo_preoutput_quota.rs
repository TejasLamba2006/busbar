mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::json;
use std::time::Duration;

// go: internal/handlers/chat/combo_preoutput_quota_test.go::TestHandleChatCompletions_ComboRotatesOnPreOutputBillingQuota
#[tokio::test]
async fn preoutput_billing_quota_stream_rotates_without_leaking_frame() {
    let sick = spawn_mock(|_, _| Reply::json(200, "data: {\"id\":\"gen-sick\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"error\":{\"code\":\"insufficient_quota\",\"message\":\"You exceeded your current quota\"}}\n\n").header("content-type", "text/event-stream")).await;
    let healthy = spawn_mock(|_, _| Reply::json(200, "data: {\"choices\":[{\"delta\":{\"content\":\"healthy answer\"}}]}\n\ndata: [DONE]\n\n").header("content-type", "text/event-stream")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-sick", 0, &sick.url);
    f.upstream_conn("deepseek", "conn-healthy", 1, &healthy.url);
    f.combo(
        "preoutput-quota",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );
    let (status, _, body) = call(&f.app(), "/chat/completions", &json!({"model":"preoutput-quota","stream":true,"messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("healthy answer"), "{body}");
    assert!(
        !body.contains("You exceeded your current quota") && !body.contains("gen-sick"),
        "{body}"
    );
    assert_eq!(sick.hits(), 1);
    assert_eq!(healthy.hits(), 1);
}

// go: internal/handlers/chat/combo_preoutput_quota_test.go::TestHandleChatCompletions_ComboDoesNotRotateOnMidStreamBillingQuota
#[tokio::test]
async fn committed_billing_quota_error_does_not_rotate() {
    let sick = spawn_mock(|_, _| {
        Reply::json(
            200,
            "data: {\"choices\":[{\"delta\":{\"content\":\"half an answer\"}}]}\n\n",
        )
        .header("content-type", "text/event-stream")
        .after(Duration::from_millis(15))
    })
    .await;
    let healthy = spawn_mock(|_, _| Reply::json(200, "data: {\"choices\":[{\"delta\":{\"content\":\"should not be served\"}}]}\n\ndata: [DONE]\n\n").header("content-type", "text/event-stream")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-sick", 0, &sick.url);
    f.upstream_conn("deepseek", "conn-healthy", 1, &healthy.url);
    f.combo(
        "midstream-quota",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );
    let (status, _, body) = call(&f.app(), "/chat/completions", &json!({"model":"midstream-quota","stream":true,"messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("half an answer"), "{body}");
    assert_eq!(sick.hits(), 1);
    assert_eq!(healthy.hits(), 0);
}
