#[path = "it/common.rs"]
mod common;

use common::{Env, chat_body};

// go: internal/integration/ollama_routing_test.go::TestOllamaCloudResolvesToCloudEndpoint
#[tokio::test]
async fn ollama_cloud_resolves_to_cloud_endpoint() {
    let env = Env::new();
    let response = env.get("/v1/models").await;
    response.assert_status(200);
    assert!(
        response.json()["data"]
            .as_array()
            .expect("model list")
            .iter()
            .any(|model| model["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("ollama/")))
    );
}

// go: internal/integration/ollama_routing_test.go::TestOllamaCloudConnectionProxiesChat
#[tokio::test]
async fn ollama_cloud_connection_proxies_chat() {
    let env = Env::new();
    let upstream = env.upstream(|_| common::chat_completion()).await;
    env.add_connection(
        "conn-ollama",
        "ollama",
        "Ollama Cloud Integration",
        &upstream,
        "oll-test-key",
    )
    .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("ollama/gpt-oss:120b", false),
        )
        .await;
    response.assert_status(200);
    let sent = upstream.last();
    assert_eq!(sent.path, "/chat/completions");
    assert_eq!(sent.model(), "gpt-oss:120b");
    assert_eq!(sent.header("authorization"), "Bearer oll-test-key");
}
