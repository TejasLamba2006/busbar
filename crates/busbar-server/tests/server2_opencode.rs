#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, chat_body};
use serde_json::json;

const FREE_TIER_ERROR: &str = r#"{"error":{"type":"FreeTierError","message":"free tier can only be used from within OpenCode"}}"#;

// go: internal/integration/opencode_free_tier_closure_test.go::TestFreeTierRefusal_ReportsUnavailableNotForbidden
#[tokio::test]
async fn free_tier_refusal_reports_unavailable_not_forbidden() {
    let env = Env::new();
    let upstream = env.upstream(|_| Reply::json(403, FREE_TIER_ERROR)).await;
    env.add_connection_data(
        "conn-free-tier",
        "opencode",
        "OpenCode",
        json!({"apiKey":"public","baseUrl":format!("{}/inference/v1/chat/completions", upstream.url)}),
    );
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("oc/deepseek-v4-flash-free", false),
        )
        .await;
    assert_eq!(response.status, 503, "{}", response.trunc());
    assert!(!response.header("retry-after").is_empty());
    assert!(response.text().contains("free_tier_unavailable"));
    assert!(!response.text().contains("FreeTierError"));
    assert_eq!(upstream.count(), 2);
}

// go: internal/integration/opencode_free_tier_closure_test.go::TestFreeTierRefusal_DoesNotCoolTheConnectionDown
#[tokio::test]
async fn free_tier_refusal_does_not_cool_the_connection_down() {
    let env = Env::new();
    let upstream = env.upstream(|_| Reply::json(403, FREE_TIER_ERROR)).await;
    env.add_connection_data(
        "conn-free-tier",
        "opencode",
        "OpenCode",
        json!({"apiKey":"public","baseUrl":format!("{}/inference/v1/chat/completions", upstream.url)}),
    );
    let body = chat_body("oc/deepseek-v4-flash-free", false);
    env.post("/v1/chat/completions", &body)
        .await
        .assert_status(503);
    let first_count = upstream.count();
    env.post("/v1/chat/completions", &body)
        .await
        .assert_status(503);
    assert!(
        upstream.count() > first_count,
        "next request must dial upstream again"
    );
}

// go: internal/integration/opencode_free_tier_closure_test.go::TestFreeTierRefusal_SurvivesATruncatedErrorBody
#[tokio::test]
async fn free_tier_refusal_survives_a_truncated_error_body() {
    // Hyper refuses to flush a head whose body falls short of its Content-Length, so the
    // short answer (Go's net/http writes it as is) is served over a raw socket.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind upstream");
    let url = format!("http://{}", listener.local_addr().expect("upstream addr"));
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 64 * 1024];
                // Drain the request so closing the socket cannot reset the answer away.
                while let Ok(Ok(read)) = tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    socket.read(&mut buffer),
                )
                .await
                {
                    if read == 0 {
                        break;
                    }
                }
                let body = r#"{"type":"error","error":{"type":"FreeTierError","message":"closed"}}"#;
                let head = "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\ncontent-length: 9999\r\nconnection: close\r\n\r\n";
                let _ = socket.write_all(format!("{head}{body}").as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    let env = Env::new();
    env.add_connection_data(
        "conn-free-tier-truncated",
        "opencode",
        "OpenCode",
        json!({"apiKey":"public","baseUrl":format!("{url}/inference/v1/chat/completions")}),
    );
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("oc/deepseek-v4-flash-free", false),
        )
        .await;
    server.abort();
    assert_eq!(response.status, 503, "{}", response.trunc());
    assert!(!response.text().contains("FreeTierError"));
}
