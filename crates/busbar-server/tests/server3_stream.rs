#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, chat_body, sse_data_lines, stream_reply};

// go: internal/integration/stream_test.go::TestStreamPassesThroughProviderErrorEnvelope
#[tokio::test]
async fn stream_passes_through_provider_error_envelope() {
    let env = Env::new();
    let upstream = env.upstream(|_| Reply::json(429, r#"{"error":{"message":"slow down","type":"rate_limit_error","code":"rate_limit_exceeded"}}"#)).await;
    env.add_connection(
        "conn-errors",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", true),
        )
        .await;
    res.assert_status(429);
    assert!(res.error_message().contains("slow down"));
}

// go: internal/integration/parity_stream_test.go::TestParityStreamRelay
#[tokio::test]
async fn parity_stream_relay() {
    let env = Env::new();
    let upstream = env.upstream(|_| stream_reply()).await;
    env.add_connection(
        "parity-deepseek",
        "deepseek",
        "Parity",
        &upstream,
        "synthetic",
    )
    .await;
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", true),
        )
        .await;
    res.assert_status(200);
    assert!(res.header("content-type").starts_with("text/event-stream"));
    assert_eq!(upstream.count(), 1);
    assert!(res.text().contains("streamed "));
    assert!(res.text().contains("reply"));
    assert_eq!(
        sse_data_lines(&res.text())
            .iter()
            .filter(|line| line.as_str() == "[DONE]")
            .count(),
        1
    );
    assert_eq!(upstream.last().model(), "deepseek-chat");
}

// go: internal/integration/stream_test.go::TestStreamMidStreamDropReportsInBandError
#[tokio::test]
async fn stream_midstream_drop_reports_error() {
    let env = Env::new();
    let upstream = env
        .upstream(|_| {
            Reply::sse(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"the answer is\"}}]}\n\n",
            )
        })
        .await;
    env.add_connection(
        "conn-drop",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", true),
        )
        .await;
    res.assert_status(200);
    assert!(res.text().contains("the answer is"));
    assert!(res.text().ends_with("data: [DONE]\n\n"));
}

