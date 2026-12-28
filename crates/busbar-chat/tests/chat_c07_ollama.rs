//! Go `ollama_routing_test.go`: Ollama Cloud and Ollama Local keep their own endpoints, and a
//! connection's endpoint override reaches the wire. Its own test binary: the private-networking
//! switch is process-wide, and a local-by-design provider must dial loopback while it is closed.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Fixture, call, fixture};
use busbar_chat::connections::SelectCtx;
use busbar_db::repo::Obj;
use serde_json::{Value, json};

const REPLY: &str = r#"{"id":"1","object":"chat.completion","model":"gpt-oss:120b","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;

fn close_private_networking() {
    // Set once to the same value by every test in this binary.
    unsafe { std::env::set_var("ALLOW_PRIVATE_NETWORKING", "false") };
}

/// An upstream on loopback that records the path of every request.
async fn upstream() -> (String, Arc<parking_lot::Mutex<Vec<String>>>) {
    let paths = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen = paths.clone();
    let app = axum::Router::new().fallback(move |request: Request<Body>| {
        let seen = seen.clone();
        async move {
            seen.lock().push(request.uri().path().to_owned());
            ([("content-type", "application/json")], REPLY)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    (url, paths)
}

fn seed(f: &Fixture, id: &str, provider: &str, auth_type: &str, data: Value) {
    f.repo
        .create_provider_connection(
            id,
            provider,
            auth_type,
            id,
            Some(1),
            &serde_json::from_value::<Obj>(data).expect("connection data"),
        )
        .expect("seed connection");
}

fn hi(model: &str) -> Value {
    json!({"model": model, "messages": [{"role": "user", "content": "hi"}]})
}

// #192: an ollama.com API key was forwarded to http://localhost:11434.
// go: internal/handlers/chat/ollama_routing_test.go::TestOllamaCloudDoesNotDialLoopback
#[test]
fn the_cloud_provider_does_not_name_loopback() {
    let config = busbar_providers::registry::get("ollama").expect("ollama provider is not registered");
    assert_eq!(
        config.base_url,
        Some("https://ollama.com/v1/chat/completions"),
        "a cloud key must not reach localhost"
    );
}

// go: internal/handlers/chat/ollama_routing_test.go::TestOllamaCloudAndLocalStaySeparate
#[test]
fn cloud_and_local_keep_distinct_endpoints() {
    let cloud = busbar_providers::registry::get("ollama").expect("ollama is registered");
    let local = busbar_providers::registry::get("ollama-local").expect("ollama-local is registered");
    assert_ne!(cloud.base_url, local.base_url, "ollama and ollama-local share a base URL");
    assert_eq!(
        local.base_url,
        Some("http://localhost:11434/v1/chat/completions"),
        "self-hosting is the whole point of that provider"
    );
}

// go: internal/handlers/chat/ollama_routing_test.go::TestGetProviderConfig_HydratesProviderSpecificBaseURL
#[tokio::test]
async fn the_stored_endpoint_override_is_the_one_dialled() {
    close_private_networking();
    let (url, paths) = upstream().await;
    let f = fixture();
    // Go's test stops at selection and config; a served chat also needs a credential (Go's
    // `handleAccountFallback` skips a keyless connection), so the row carries the placeholder key.
    seed(&f, "conn-ollama", "ollama-local", "none", json!({"apiKey": "none", "providerSpecificData": {"baseUrl": url}}));

    let selected = f
        .state
        .get_best_connection("ollama-local", "conn-ollama", &[], "", &SelectCtx::default())
        .unwrap_or_else(|error| panic!("get_best_connection: {}", error.0));
    assert_eq!(selected.data.base_url, url, "the stored override is hydrated into the connection data");

    // A bare host gains the chat-completions route, and the registry's loopback port is not used.
    let (status, _, body) = call(&f.app(), "/chat/completions", &hi("ollama-local/llama3")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(*paths.lock(), ["/v1/chat/completions"]);
}

// go: internal/handlers/chat/ollama_routing_test.go::TestGetProviderConfig_TopLevelBaseURLWinsAndKeepsRoute
#[tokio::test]
async fn a_top_level_base_url_wins_and_a_full_route_is_left_intact() {
    close_private_networking();
    let (url, paths) = upstream().await;
    let f = fixture();
    seed(
        &f,
        "conn-both",
        "ollama",
        "apikey",
        json!({
            "apiKey": "sk-x",
            "baseUrl": format!("{url}/v1/chat/completions"),
            "providerSpecificData": {"baseUrl": "http://127.0.0.1:9"},
            "allowPrivateNetworking": true,
        }),
    );

    let (status, _, body) = call(&f.app(), "/chat/completions", &hi("ollama/gpt-oss:120b")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(*paths.lock(), ["/v1/chat/completions"], "the top-level baseUrl is dialled, untouched");
}

// go: internal/handlers/chat/ollama_routing_test.go::TestOllamaConnectionProxiesToConfiguredUpstream
#[tokio::test]
async fn an_ollama_connection_reaches_its_configured_upstream() {
    close_private_networking();
    let (url, paths) = upstream().await;
    let f = fixture();
    seed(
        &f,
        "conn-ollama-e2e",
        "ollama",
        "apikey",
        json!({"apiKey": "oll-test-key", "baseUrl": url, "allowPrivateNetworking": true}),
    );

    let (status, _, body) = call(&f.app(), "/chat/completions", &hi("ollama/gpt-oss:120b")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(*paths.lock(), ["/v1/chat/completions"]);
}

// go: internal/handlers/chat/ollama_routing_test.go::TestOllamaLocalChatPermitsLoopback
#[tokio::test]
async fn ollama_local_dials_loopback_while_private_networking_is_closed() {
    close_private_networking();
    let (url, paths) = upstream().await;
    let f = fixture();
    seed(
        &f,
        "conn-ollama-local",
        "ollama-local",
        "none",
        json!({"apiKey": "none", "baseUrl": format!("{url}/v1/chat/completions")}),
    );

    let (status, _, body) = call(&f.app(), "/chat/completions", &hi("ollama-local/llama3")).await;
    assert_eq!(status, StatusCode::OK, "expected 200 from ollama-local on loopback: {body}");
    assert_eq!(*paths.lock(), ["/v1/chat/completions"]);
}
