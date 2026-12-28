mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use common::{call, chat, fixture};
use busbar_chat::connections::filter_azure_deployment_pools;
use busbar_db::repo::ProviderConnection;
use parking_lot::Mutex;
use serde_json::json;

fn azure_conn(id: &str, data: &str) -> ProviderConnection {
    serde_json::from_value(json!({
        "id": id, "provider": "azure", "authType": "apikey", "isActive": 1, "data": data,
        "createdAt": "2026-07-18T00:00:00Z", "updatedAt": "2026-07-18T00:00:00Z"
    }))
    .expect("connection row")
}

fn ids(conns: &[ProviderConnection]) -> Vec<String> {
    conns.iter().map(|conn| conn.id.clone()).collect()
}

// go: internal/handlers/chat/azure_deployment_pool_test.go::TestFilterAzureDeploymentPools
#[test]
fn filter_azure_deployment_pools_routes_to_the_owner() {
    let legacy = azure_conn(
        "legacy",
        r#"{"providerSpecificData":{"deployment":"fixed-deployment"}}"#,
    );
    let pool_a = azure_conn(
        "pool-a",
        r#"{"providerSpecificData":{"deploymentMode":"pool","enabledModels":["assistant-a"]}}"#,
    );
    let pool_b = azure_conn(
        "pool-b",
        r#"{"providerSpecificData":{"azureEndpoint":"https://example.openai.azure.com/","deploymentMode":"pool","enabledModels":["assistant-b"]}}"#,
    );
    let all = || vec![legacy.clone(), pool_a.clone(), pool_b.clone()];
    for (name, model, want) in [
        (
            "pooled model selects its owner",
            "assistant-b",
            vec!["pool-b"],
        ),
        (
            "fixed-deployment name is unlisted by pools, keeps everything",
            "fixed-deployment",
            vec!["legacy", "pool-a", "pool-b"],
        ),
        (
            "unlisted model keeps every connection",
            "unlisted-model",
            vec!["legacy", "pool-a", "pool-b"],
        ),
    ] {
        assert_eq!(
            ids(&filter_azure_deployment_pools("azure", all(), model)),
            want,
            "{name}"
        );
    }
    // Other providers and modelless requests are untouched.
    assert_eq!(
        filter_azure_deployment_pools("openai", vec![legacy.clone()], "assistant-b").len(),
        1,
        "non-azure provider was filtered"
    );
    assert_eq!(
        filter_azure_deployment_pools("azure", vec![legacy], "").len(),
        1,
        "modelless request was filtered"
    );
}

/// The Azure executor reads its endpoint, deployment and API version from the process
/// environment, so these tests take turns.
static ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Seen {
    uri: String,
    api_key: String,
    accept: String,
}

/// An upstream recording every request's URI and the headers the Azure lane sets.
async fn spawn_capture(
    status: u16,
    content_type: &'static str,
    body: &'static str,
) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = Router::new().fallback(move |request: Request<Body>| {
        let log = log.clone();
        async move {
            let header = |name: &str| {
                request
                    .headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned()
            };
            log.lock().push(Seen {
                uri: request.uri().to_string(),
                api_key: header("api-key"),
                accept: header("accept"),
            });
            axum::response::Response::builder()
                .status(status)
                .header("content-type", content_type)
                .body(Body::from(body))
                .expect("response")
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    (url, seen)
}

fn set_env(name: &str, value: &str) {
    // SAFETY: every test in this binary that touches the environment holds `ENV`.
    unsafe { std::env::set_var(name, value) }
}

fn clear_env() {
    for name in ["AZURE_ENDPOINT", "AZURE_DEPLOYMENT", "AZURE_API_VERSION"] {
        // SAFETY: see `set_env`.
        unsafe { std::env::remove_var(name) }
    }
}

fn azure_fixture(url: &str) -> common::Fixture {
    let f = fixture();
    f.insert_conn(
        "azure",
        "conn-azure",
        1,
        &json!({"apiKey": "sk-azure", "baseUrl": url, "allowPrivateNetworking": true}).to_string(),
    );
    f
}

// go: internal/handlers/chat/azure_handler_test.go::TestForwardAzureRequest_Success
#[tokio::test]
async fn forward_azure_request_success() {
    let _guard = ENV.lock().await;
    clear_env();
    let (url, seen) = spawn_capture(
        200,
        "application/json",
        r#"{"id":"test","choices":[{"message":{"content":"azure ok"}}],"usage":{}}"#,
    )
    .await;
    set_env("AZURE_ENDPOINT", &url);
    set_env("AZURE_DEPLOYMENT", "gpt-4");
    set_env("AZURE_API_VERSION", "2024-10-01-preview");
    let f = azure_fixture(&url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("azure/gpt-4")).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("azure ok"),
        "expected content in response, got {body}"
    );
    let seen = seen.lock();
    assert_eq!(seen[0].api_key, "sk-azure");
    assert!(
        seen[0].uri.contains("deployments/gpt-4/chat/completions"),
        "expected deployments path, got {}",
        seen[0].uri
    );
    assert!(
        seen[0].uri.contains("api-version=2024-10-01-preview"),
        "expected api-version, got {}",
        seen[0].uri
    );
    clear_env();
}

// go: internal/handlers/chat/azure_handler_test.go::TestForwardAzureRequest_Stream
#[tokio::test]
async fn forward_azure_request_stream() {
    let _guard = ENV.lock().await;
    clear_env();
    let (url, seen) = spawn_capture(
        200,
        "text/event-stream",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n",
    )
    .await;
    set_env("AZURE_ENDPOINT", &url);
    let f = azure_fixture(&url);
    let mut request = chat("azure/gpt-4");
    request["stream"] = json!(true);
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("hi"), "expected stream content, got {body}");
    assert_eq!(
        seen.lock()[0].accept,
        "text/event-stream",
        "expected SSE accept header"
    );
    clear_env();
}

// go: internal/handlers/chat/azure_handler_test.go::TestForwardAzureRequest_UpstreamError
#[tokio::test]
async fn forward_azure_request_upstream_error() {
    let _guard = ENV.lock().await;
    clear_env();
    let (url, _seen) = spawn_capture(401, "application/json", r#"{"error":"unauthorized"}"#).await;
    set_env("AZURE_ENDPOINT", &url);
    let f = azure_fixture(&url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("azure/x")).await;
    assert_eq!(status, 401, "{body}");
    clear_env();
}

// go: internal/handlers/chat/azure_model_path_test.go::TestForwardAzureRequest_EscapesDeploymentSegment
#[tokio::test]
async fn forward_azure_request_escapes_deployment_segment() {
    let _guard = ENV.lock().await;
    clear_env();
    let (url, seen) = spawn_capture(
        200,
        "application/json",
        r#"{"id":"x","choices":[{"message":{"content":"ok"}}],"usage":{}}"#,
    )
    .await;
    set_env("AZURE_ENDPOINT", &url);
    set_env("AZURE_DEPLOYMENT", "synthetic/deployment-v1");
    set_env("AZURE_API_VERSION", "2024-10-01-preview");
    let f = azure_fixture(&url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("azure/synthetic/deployment-v1"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let seen = seen.lock();
    assert_eq!(seen.len(), 1, "upstream hits");
    assert_eq!(
        seen[0].uri.split('?').next(),
        Some("/openai/deployments/synthetic%2Fdeployment-v1/chat/completions"),
        "upstream path"
    );
    assert_eq!(
        seen[0].uri.split_once('?').map(|(_, query)| query),
        Some("api-version=2024-10-01-preview"),
        "upstream query"
    );
    clear_env();
}
