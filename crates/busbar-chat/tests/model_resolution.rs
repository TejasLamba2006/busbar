use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{Request, StatusCode},
    response::IntoResponse,
    routing::post,
};
use busbar_chat::{ChatState, routes};
use busbar_db::{
    Db, SqlExt,
    repo::{Obj, Repo},
    schema::ensure_core_schema,
};
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tower::ServiceExt;

async fn upstream(State(calls): State<Arc<AtomicUsize>>) -> impl IntoResponse {
    calls.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({
        "id": "chatcmpl-node",
        "object": "chat.completion",
        "model": "gpt-4o-mini",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "node ok"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 2, "completion_tokens": 1}
    }))
}

#[tokio::test]
async fn model_alias_and_custom_node_prefix_resolve_end_to_end() {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let calls = Arc::new(AtomicUsize::new(0));
    let mock = Router::new()
        .route("/v1/chat/completions", post(upstream))
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock bind");
    let address = listener.local_addr().expect("mock address");
    tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("mock server");
    });

    let mut node_data = Obj::new();
    node_data.insert("prefix".into(), json!("local"));
    node_data.insert("apiType".into(), json!("chat"));
    node_data.insert(
        "baseUrl".into(),
        json!(format!("http://{address}/v1/chat/completions")),
    );
    repo.create_provider_node(
        "anthropic",
        Some("openai-compatible"),
        Some("Local"),
        &node_data,
    )
    .expect("node");
    let mut connection_data = Obj::new();
    connection_data.insert(
        "baseUrl".into(),
        json!(format!("http://{address}/v1/chat/completions")),
    );
    connection_data.insert("apiKey".into(), json!("node-token"));
    connection_data.insert("allowPrivateNetworking".into(), json!(true));
    repo.create_provider_connection(
        "local-connection",
        "anthropic",
        "apikey",
        "local",
        Some(1),
        &connection_data,
    )
    .expect("connection");
    db.with(|conn| {
        conn.execute(
            "INSERT INTO kv(scope, key, value) VALUES('modelAliases', 'friendly', 'local/gpt-4o-mini')",
            [],
        )
        .db()?;
        Ok(())
    })
    .expect("alias");

    let app = routes().with_state(ChatState::new(db, repo));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "friendly",
                        "messages": [{"role": "user", "content": "hi"}]
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("route");
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body");
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let response: Value = serde_json::from_slice(&body).expect("response JSON");
    assert_eq!(response["choices"][0]["message"]["content"], "node ok");

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "local/gpt-4o-mini",
                        "messages": [{"role": "user", "content": "hi"}]
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    for path in [
        "/models/info?id=friendly",
        "/v1/models/info?id=friendly",
        "/api/v1/models/info?id=friendly",
        "/api/models/info?id=friendly",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("route");
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body: Value = serde_json::from_slice(
            &to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("model info body"),
        )
        .expect("model info JSON");
        assert_eq!(body["id"], "friendly");
        assert_eq!(body["owned_by"], "anthropic");
    }
}
