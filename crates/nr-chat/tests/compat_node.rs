use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Request, StatusCode},
    response::IntoResponse,
    routing::post,
};
use nr_chat::{ChatState, routes};
use nr_db::{
    Db,
    repo::{Obj, Repo},
    schema::ensure_core_schema,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tower::ServiceExt;

#[derive(Default)]
struct Seen {
    paths: Mutex<Vec<String>>,
    auth: Mutex<Vec<String>>,
}

async fn chat_lane(
    State(seen): State<Arc<Seen>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    request: Request<Body>,
) -> axum::response::Response {
    seen.paths.lock().push(uri.path().to_owned());
    seen.auth.lock().push(
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
    );
    let body = to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let stream = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| value.get("stream").and_then(Value::as_bool))
        .unwrap_or(false);
    if stream {
        return ([("content-type", "text/event-stream")], "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n").into_response();
    }
    axum::Json(json!({"id":"c1","object":"chat.completion","model":"mock-model","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}})).into_response()
}

async fn mock(seen: Arc<Seen>) -> String {
    let router = Router::new()
        .route("/v1/chat/completions", post(chat_lane))
        .route("/radeon/api/v1/chat/completions", post(chat_lane))
        .with_state(seen);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("mock server");
    });
    format!("http://{address}")
}

fn obj(value: Value) -> Obj {
    value.as_object().cloned().expect("object")
}

fn app() -> (NamedTempFile, Arc<Repo>, Router) {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let app = routes().with_state(ChatState::new(db, repo.clone()));
    (file, repo, app)
}

async fn post_chat(app: &Router, body: Value) -> (StatusCode, Vec<u8>) {
    let response = app
        .clone()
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
    let status = response.status();
    (
        status,
        to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("body")
            .to_vec(),
    )
}

// The migration repro: a custom openai-compatible node whose base URL lives only in
// providerSpecificData (connection) and in the node row; requested as `prefix/model`.
// go: internal/handlers/chat/compatible_node_lane_test.go::TestCompatibleNodeRequestReachesChatLane
#[tokio::test]
async fn custom_node_with_nested_base_url_reaches_chat_lane() {
    let seen = Arc::new(Seen::default());
    let base = mock(seen.clone()).await;
    let (_file, repo, app) = app();
    repo.create_provider_node(
        "openai-compatible-chat-bench",
        Some("openai-compatible"),
        Some("bench"),
        &obj(json!({"prefix":"mock","apiType":"chat","baseUrl":format!("{base}/v1")})),
    )
    .expect("node");
    repo.create_provider_connection(
        "conn-bench",
        "openai-compatible-chat-bench",
        "apikey",
        "bench",
        Some(1),
        &obj(json!({
            "apiKey":"sk-mock-key",
            "allowPrivateNetworking":true,
            "providerSpecificData":{"baseUrl":format!("{base}/v1")}
        })),
    )
    .expect("connection");

    for stream in [false, true] {
        let (status, body) = post_chat(
            &app,
            json!({"model":"mock/mock-model","stream":stream,"messages":[{"role":"user","content":"hi"}]}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "stream={stream}: {}",
            String::from_utf8_lossy(&body)
        );
        assert!(
            String::from_utf8_lossy(&body).contains("ok"),
            "stream={stream}"
        );
    }
    assert_eq!(
        *seen.paths.lock(),
        ["/v1/chat/completions", "/v1/chat/completions"]
    );
    assert_eq!(seen.auth.lock()[0], "Bearer sk-mock-key");
}

// A connection with no baseUrl falls back to the node row, and a node path beyond the
// version prefix gains the chat lane (#768).
// go: internal/handlers/chat/compatible_node_lane_test.go::TestGetProviderConfig_NodeRowBaseURLGetsItsLane
// go: internal/handlers/chat/compatible_node_lane_test.go::TestGetProviderConfig_CompatibleNodeBaseURLKeepsItsPath
#[tokio::test]
async fn node_row_base_url_gets_its_lane() {
    let seen = Arc::new(Seen::default());
    let base = mock(seen.clone()).await;
    let (_file, repo, app) = app();
    repo.create_provider_node(
        "openai-compatible-chat-amd",
        Some("openai-compatible"),
        Some("amd"),
        &obj(json!({"prefix":"amd","apiType":"chat","baseUrl":format!("{base}/radeon/api/v1")})),
    )
    .expect("node");
    repo.create_provider_connection(
        "conn-amd",
        "openai-compatible-chat-amd",
        "apikey",
        "amd1",
        Some(1),
        &obj(json!({"apiKey":"rc-test","allowPrivateNetworking":true})),
    )
    .expect("connection");
    let (status, body) = post_chat(
        &app,
        json!({"model":"amd/DeepSeek-V4-Flash","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(*seen.paths.lock(), ["/radeon/api/v1/chat/completions"]);
}
