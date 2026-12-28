//! OpenCode Zen transient-overload retry.
use std::time::{Duration, Instant};

use crate::common::*;
use crate::util::*;
use serde_json::{Value, json};

const OVERLOADED_BODY: &str = r#"{"error":{"code":"service_overloaded","message":"Error from provider (Console): The backend is temporarily overloaded. Please retry.","type":"server_error"}}"#;

fn responses_stream(text: &str) -> String {
    format!(
        "data: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_zen\",\"output\":[{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"{text}\"}}]}}]}}}}\n\n"
    )
}

fn responses_request() -> Value {
    json!({
        "model": "ocz/muse-spark-1.3",
        "stream": true,
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "ping"}]}],
    })
}

// go: internal/integration/transient_retry_test.go::TestOpenCodeZenRecoversFromTransientOverload
#[tokio::test]
async fn open_code_zen_recovers_from_transient_overload() {
    let env = Env::new();
    let up = env
        .upstream(|req| {
            if req.n == 1 {
                Reply::json(503, OVERLOADED_BODY)
            } else {
                Reply::new(200, "text/event-stream", responses_stream("recovered"))
            }
        })
        .await;
    env.add_zen_connection(&up);
    let res = env.post("/v1/responses", &responses_request()).await;
    assert_eq!(res.status, 200, "a recovered upstream must serve the turn: {}", res.trunc());
    assert!(res.text().contains("recovered"), "the served answer must carry upstream text: {}", res.trunc());
    assert!(up.count() >= 2, "expected the gateway to re-send after the 503, got {} attempt(s)", up.count());
}

// go: internal/integration/transient_retry_test.go::TestOpenCodeZenRetryKeepsTheSameModelOnTheWire
#[tokio::test]
async fn open_code_zen_retry_keeps_the_same_model_on_the_wire() {
    let env = Env::new();
    let up = env
        .upstream(|req| {
            if req.n == 1 {
                Reply::new(503, "text/plain", OVERLOADED_BODY)
            } else {
                Reply::new(200, "text/event-stream", responses_stream("same-model"))
            }
        })
        .await;
    env.add_zen_connection(&up);
    env.post("/v1/responses", &responses_request()).await.assert_status(200);
    let sent = up.last();
    assert_eq!(sent.path, "/zen/v1/responses");
    assert_eq!(sent.model(), "muse-spark-1.3", "the retry must re-send the same bare model id");
}

// go: internal/integration/transient_retry_test.go::TestOpenCodeZenDoesNotRetryClientErrors
#[tokio::test]
async fn open_code_zen_does_not_retry_client_errors() {
    let env = Env::new();
    let up = env
        .upstream(|_| Reply::json(400, r#"{"error":{"message":"unknown model"}}"#))
        .await;
    env.add_zen_connection(&up);
    let res = env.post("/v1/responses", &responses_request()).await;
    assert_eq!(res.status, 400, "want the upstream 400 verbatim: {}", res.trunc());
    assert_eq!(up.count(), 1, "a 400 must not be re-sent");
}

// go: internal/integration/transient_retry_test.go::TestOpenCodeZenDoesNotRetryRateLimits
#[tokio::test]
async fn open_code_zen_does_not_retry_rate_limits() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::json(
                429,
                r#"{"error":{"message":"rate limit exceeded","type":"rate_limit_error"}}"#,
            )
        })
        .await;
    env.add_zen_connection(&up);
    let res = env.post("/v1/responses", &responses_request()).await;
    assert_ne!(res.status, 200, "a rate-limited upstream must not produce a served answer");
    assert_eq!(up.count(), 1, "a 429 must be handed to account fallback unrepeated");
}

// go: internal/integration/transient_retry_test.go::TestOpenCodeZenRetryStopsWhenTheClientDisconnects
#[tokio::test]
async fn open_code_zen_retry_stops_when_the_client_disconnects() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(503, OVERLOADED_BODY)).await;
    env.add_zen_connection(&up);
    let (gateway, server) = serve_live(&env).await;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(300))
        .build()
        .expect("client");
    let start = Instant::now();
    let sent = client
        .post(format!("{gateway}/v1/responses"))
        .bearer_auth(&env.api_key)
        .json(&responses_request())
        .send()
        .await;
    if let Ok(response) = sent {
        assert_ne!(response.status().as_u16(), 200, "an always-overloaded upstream cannot serve this turn");
    }
    let elapsed = start.elapsed();
    server.abort();
    assert!(
        elapsed < Duration::from_secs(3),
        "client hung up after 300ms but the request ran {elapsed:?}"
    );
}
