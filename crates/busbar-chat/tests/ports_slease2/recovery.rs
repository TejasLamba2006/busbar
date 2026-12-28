//! Transparent stream recovery switched by the `streamRecoveryEnabled` setting (Go
//! `resilience.StreamRecoveryEnabled`: a set env var wins, otherwise the database value).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{Router, body::Body, http::Request, response::Response};
use bytes::Bytes;
use futures::StreamExt;
use serde_json::json;
use tower::ServiceExt;

use crate::common::fixture;

/// An upstream whose first stream dies after one chunk; every later one completes.
async fn cutting_upstream() -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = Router::new().fallback(move |_: Request<Body>| {
        let attempt = counter.fetch_add(1, Ordering::SeqCst) + 1;
        async move {
            let stream = async_stream::stream! {
                yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"Hello there, this is a normal answer\"}}]}\n\n",
                ));
                if attempt == 1 {
                    // The opening chunk has to reach the wire before the connection dies.
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                    yield Err(std::io::Error::other("upstream cut the stream"));
                    return;
                }
                yield Ok(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"llo\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n",
                ));
            };
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(stream))
                .expect("response")
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("upstream") });
    (url, hits)
}

async fn stream_through_route(settings: Option<&str>) -> (usize, String) {
    let (url, hits) = cutting_upstream().await;
    let f = fixture();
    f.upstream_conn("openai", "rec-a", 1, &url);
    if let Some(settings) = settings {
        f.raw_settings(settings);
    }
    let body = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let response = f
        .app()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(response.status(), 200);
    let mut text = String::new();
    let mut frames = response.into_body().into_data_stream();
    while let Some(Ok(frame)) = frames.next().await {
        text.push_str(&String::from_utf8_lossy(&frame));
    }
    (hits.load(Ordering::SeqCst), text)
}

// go: internal/handlers/chat/stream_recovery_lane_test.go::TestForwardRequest_StreamRecoveryRetriesTruncation
#[tokio::test]
async fn an_early_cut_is_reopened_invisibly_when_the_setting_is_on() {
    let (hits, text) = stream_through_route(Some(r#"{"streamRecoveryEnabled":true}"#)).await;
    assert_eq!(hits, 2, "the cut stream was reopened once: {text}");
    assert_eq!(text.matches("Hello there").count(), 1, "the client sees the opening once: {text}");
    assert!(text.contains("finish_reason"), "{text}");
    assert_eq!(text.matches("data: [DONE]").count(), 1, "want exactly one [DONE]: {text}");
}

#[tokio::test]
async fn an_early_cut_reaches_the_client_when_the_setting_is_off() {
    for settings in [None, Some(r#"{"streamRecoveryEnabled":false}"#)] {
        let (hits, text) = stream_through_route(settings).await;
        assert_eq!(hits, 1, "no reopen without the switch: {text}");
        assert!(!text.contains("finish_reason"), "{text}");
    }
}
