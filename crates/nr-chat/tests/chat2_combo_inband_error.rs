mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::json;

// go: internal/handlers/chat/combo_inband_error_test.go::TestHandleChatCompletions_ComboDoesNotFailoverOnInbandError
#[tokio::test]
async fn combo_stream_preserves_inband_error_without_failing_over() {
    let sick = spawn_mock(|_, _| {
        Reply::json(
            200,
            "data: {\"id\":\"gen-sick\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"sick-model\",\"choices\":[],\"error\":{\"code\":502,\"message\":\"sick downstream unavailable\"}}\n\n",
        )
        .header("content-type", "text/event-stream")
    })
    .await;
    let healthy = spawn_mock(|_, _| {
        Reply::json(200, "data: {\"choices\":[{\"delta\":{\"content\":\"should not be served\"}}]}\n\ndata: [DONE]\n\n")
            .header("content-type", "text/event-stream")
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-sick", 0, &sick.url);
    f.upstream_conn("deepseek", "conn-healthy", 1, &healthy.url);
    f.combo(
        "inband-no-failover",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );
    let (status, headers, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"inband-no-failover","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    ).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let _ = headers;
    assert_eq!(sick.hits(), 1);
    assert_eq!(healthy.hits(), 0);
    assert!(
        body.contains("sick downstream unavailable"),
        "the in-band error frame must reach the client: {body}"
    );
}
