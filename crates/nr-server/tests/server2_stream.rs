#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, chat_body, sse_data_lines, stream_reply};

// go: internal/integration/stream_test.go::TestStreamCompletionRelaysEvents
#[tokio::test]
async fn stream_completion_relays_events() {
    let env = Env::new();
    let upstream = env.upstream(|_| stream_reply()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek Integration",
        &upstream,
        "sk-upstream",
    )
    .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", true),
        )
        .await;
    response.assert_status(200);
    assert!(
        response
            .header("content-type")
            .contains("text/event-stream")
    );
    let payloads = sse_data_lines(&response.text());
    assert!(!payloads.is_empty());
    assert_eq!(payloads.last().map(String::as_str), Some("[DONE]"));
    assert!(response.text().contains("streamed "));
    let sent = upstream.last();
    assert!(sent.header("accept").contains("text/event-stream"));
    assert_eq!(sent.model(), "deepseek-chat");
}

// go: internal/integration/stream_encoding_test.go::TestStreamAdvertisesIdentityEncoding
#[tokio::test]
async fn stream_advertises_identity_encoding() {
    let env = Env::new();
    let upstream = env.upstream(|_| stream_reply()).await;
    env.add_connection(
        "conn-ident-chat",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", true),
        )
        .await;
    response.assert_status(200);
    assert_eq!(upstream.last().header("accept-encoding"), "identity");
}

// go: internal/integration/stream_encoding_test.go::TestStreamAdvertisesIdentityEncoding
#[tokio::test]
async fn stream_identity_does_not_change_non_stream_encoding() {
    let env = Env::new();
    let upstream = env.upstream(|_| common::chat_completion()).await;
    env.add_connection(
        "conn-ident-nostream",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    response.assert_status(200);
    assert!(upstream.last().header("accept-encoding").contains("gzip"));
}

// go: internal/integration/stream_encoding_test.go::TestStreamAdvertisesIdentityEncoding
#[tokio::test]
async fn stream_unwraps_noncompliant_gzip_upstream() {
    use std::{io::Write, time::Duration};

    let mut compressed = Vec::new();
    {
        let mut encoder =
            flate2::write::GzEncoder::new(&mut compressed, flate2::Compression::default());
        for index in 0..5 {
            writeln!(encoder, "data: {{\"id\":\"gzip\",\"choices\":[{{\"delta\":{{\"content\":\"t{index} \"}},\"finish_reason\":null}}]}}")
                .expect("write SSE frame");
            writeln!(encoder).expect("terminate SSE frame");
        }
        encoder.finish().expect("finish gzip stream");
    }
    let encoded = compressed.clone();
    let env = Env::new();
    let upstream = env
        .upstream(move |_| {
            Reply::new(200, "text/event-stream", encoded.clone())
                .header("content-encoding", "gzip")
                .paced(vec![(Duration::ZERO, encoded.clone())])
        })
        .await;
    env.add_connection(
        "conn-gzip-rebel",
        "deepseek",
        "Rebel",
        &upstream,
        "sk-upstream",
    )
    .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", true),
        )
        .await;
    response.assert_status(200);
    assert_eq!(response.text().matches("\"content\":\"t").count(), 5);
}
