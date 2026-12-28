// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_ComboFallback
#[tokio::test]
async fn combo_fallback_and_round_robin_dispatch() {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let calls = Arc::new(AtomicUsize::new(0));
    let mock = Router::new()
        .route("/v1/chat/completions", post(retryable_then_success))
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock bind");
    let address = listener.local_addr().expect("mock address");
    tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("mock server");
    });
    for (id, priority) in [("first", 1), ("second", 2)] {
        let mut data = Obj::new();
        data.insert(
            "baseUrl".into(),
            json!(format!("http://{address}/v1/chat/completions")),
        );
        data.insert("apiKey".into(), json!(id));
        data.insert("allowPrivateNetworking".into(), json!(true));
        repo.create_provider_connection(id, "anthropic", "apikey", id, Some(priority), &data)
            .expect("connection");
    }
    repo.create_combo(
        "combo-1",
        "fallback-combo",
        Some("fallback"),
        r#"["anthropic/claude-3-5-sonnet-20241022"]"#,
        "",
        "fallback",
    )
    .expect("fallback combo");
    repo.create_combo(
        "combo-2",
        "rr-combo",
        Some("round-robin"),
        r#"["anthropic/claude-3-5-sonnet-20241022","anthropic/claude-sonnet-4-20250514"]"#,
        "",
        "round-robin",
    )
    .expect("rr combo");
    busbar_db::settings::set_combo_strategy(
        &db,
        "rr-combo",
        &busbar_db::settings::ComboStrategy {
            strategy: "round-robin".into(),
            sticky_limit: 1,
            ..Default::default()
        },
    )
    .expect("round robin setting");
    let app = routes().with_state(ChatState::new(db, repo.clone()));
    let fallback = call(
        &app,
        "/chat/completions",
        json!({"model":"fallback-combo","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(fallback.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let round_robin = call(
        &app,
        "/chat/completions",
        json!({"model":"rr-combo","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(round_robin.status(), StatusCode::OK);
}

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
    Db,
    repo::{CreateApiKeyParams, Obj, Repo},
    schema::ensure_core_schema,
};
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tower::ServiceExt;

async fn openai(
    State(calls): State<Arc<AtomicUsize>>,
    request: Request<Body>,
) -> impl IntoResponse {
    calls.fetch_add(1, Ordering::SeqCst);
    // Go `chat_messages.go` (`claudeNative := provider == "claude" || provider == "anthropic"`,
    // `translateResponse = false`): a Messages client keeps its wire on Anthropic's ids whatever
    // the base URL, and the reply passes through as the upstream wrote it. The Messages lane is
    // the one that stamps `anthropic-version`, so it gets a Claude-shaped answer here.
    if request.headers().contains_key("anthropic-version") {
        return ([("content-type", "application/json")], axum::Json(json!({"id":"msg_1","type":"message","role":"assistant","model":"claude-3-5-sonnet","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":1}}))).into_response();
    }
    let body = to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        ([("content-type", "text/event-stream")], "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"model\":\"gpt-4o-mini\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n").into_response()
    } else {
        ([("content-type", "application/json")], axum::Json(json!({"id":"chatcmpl-1","object":"chat.completion","model":"gpt-4o-mini","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}))).into_response()
    }
}

async fn fixture() -> (Router, tempfile::NamedTempFile, Arc<Repo>, Arc<AtomicUsize>) {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let calls = Arc::new(AtomicUsize::new(0));
    let mock = Router::new()
        .route("/v1/chat/completions", post(openai))
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock bind");
    let address = listener.local_addr().expect("mock address");
    tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("mock server");
    });
    let mut data = Obj::new();
    data.insert(
        "baseUrl".into(),
        json!(format!("http://{address}/v1/chat/completions")),
    );
    data.insert("apiKey".into(), json!("test-token"));
    data.insert("allowPrivateNetworking".into(), json!(true));
    repo.create_provider_connection("test-1", "anthropic", "apikey", "mock", Some(1), &data)
        .expect("connection");
    repo.create_api_key(CreateApiKeyParams {
        id: "test-key-id".into(),
        key: "valid-test-key".into(),
        name: Some("test".into()),
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("api key");
    (
        routes().with_state(ChatState::new(db, repo.clone())),
        file,
        repo,
        calls,
    )
}

async fn call(app: &Router, path: &str, body: Value) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("route")
}

async fn retryable_then_success(State(calls): State<Arc<AtomicUsize>>) -> axum::response::Response {
    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
        (
            StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({"error":{"message":"rate limited"}})),
        )
            .into_response()
    } else {
        axum::Json(json!({"id":"chatcmpl-2","object":"chat.completion","model":"claude-3-5-sonnet","choices":[{"index":0,"message":{"role":"assistant","content":"recovered"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}})).into_response()
    }
}

// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_AccountFallback_429
#[tokio::test]
async fn rate_limited_account_fails_over_and_persists_model_cooldown() {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let calls = Arc::new(AtomicUsize::new(0));
    let mock = Router::new()
        .route("/v1/chat/completions", post(retryable_then_success))
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock bind");
    let address = listener.local_addr().expect("mock address");
    tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("mock server");
    });
    for (id, priority) in [("first", 1), ("second", 2)] {
        let mut data = Obj::new();
        data.insert(
            "baseUrl".into(),
            json!(format!("http://{address}/v1/chat/completions")),
        );
        data.insert("apiKey".into(), json!(id));
        data.insert("allowPrivateNetworking".into(), json!(true));
        repo.create_provider_connection(id, "anthropic", "apikey", id, Some(priority), &data)
            .expect("connection");
    }
    let app = routes().with_state(ChatState::new(db, repo.clone()));
    let response = call(&app, "/chat/completions", json!({"model":"anthropic/claude-3-5-sonnet-20241022","messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let response: Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("response body"),
    )
    .expect("response json");
    assert_eq!(response["choices"][0]["message"]["content"], "recovered");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let first = repo
        .get_provider_connection_by_id("first")
        .expect("first connection")
        .expect("row");
    let data: Value = serde_json::from_str(&first.data).expect("connection data");
    assert!(
        data.get("modelLock_claude-3-5-sonnet-20241022")
            .and_then(Value::as_str)
            .is_some(),
        "{data}"
    );
}

// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_NonStreaming
// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_Streaming
// go: internal/handlers/chat/chat_test.go::TestHandleMessages_ClaudeFormat
#[tokio::test]
async fn chat_stream_messages_responses_and_models_reach_mock_provider() {
    let (app, _file, repo, calls) = fixture().await;
    let body = json!({"model":"anthropic/claude-3-5-sonnet-20241022","messages":[{"role":"user","content":"hi"}]});
    let nonstream = call(&app, "/chat/completions", body.clone()).await;
    assert_eq!(nonstream.status(), StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(
            &to_bytes(nonstream.into_body(), 1024 * 1024).await.unwrap()
        )
        .unwrap()["choices"][0]["message"]["content"],
        "ok"
    );
    let streaming = call(
        &app,
        "/chat/completions",
        json!({"model":"anthropic/claude-3-5-sonnet-20241022","messages":[],"stream":true}),
    )
    .await;
    assert_eq!(streaming.status(), StatusCode::OK);
    assert!(
        to_bytes(streaming.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .starts_with(b"data:")
    );
    let messages = call(&app, "/messages", body.clone()).await;
    assert_eq!(messages.status(), StatusCode::OK);
    let messages: Value =
        serde_json::from_slice(&to_bytes(messages.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(messages["content"][0]["text"], "ok");
    let responses = call(
        &app,
        "/responses",
        json!({"model":"anthropic/claude-3-5-sonnet-20241022","input":"hi"}),
    )
    .await;
    assert_eq!(responses.status(), StatusCode::OK);
    let responses: Value =
        serde_json::from_slice(&to_bytes(responses.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(responses["output"][0]["content"][0]["text"], "ok");
    let api_key = repo
        .get_api_key_by_key("valid-test-key")
        .expect("key lookup")
        .expect("key row");
    let mut request = Request::builder()
        .uri("/models")
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(busbar_auth::AuthenticatedApiKey(api_key));
    let models = app.clone().oneshot(request).await.unwrap();
    assert_eq!(models.status(), StatusCode::OK);
    let models: Value =
        serde_json::from_slice(&to_bytes(models.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert!(
        models["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == "anthropic/claude-3-5-sonnet-20241022")
    );
    // Usage rows land through the off-path writer, with the client's `/v1` request path.
    let mut logged = false;
    for _ in 0..100 {
        logged = repo
            .get_recent_usage_history(10)
            .unwrap()
            .iter()
            .any(|row| row.endpoint == "/v1/chat/completions");
        if logged {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(logged, "no usage row for /v1/chat/completions");
    assert_eq!(calls.load(Ordering::SeqCst), 4);

    for path in ["/models", "/v1/models", "/api/models"] {
        let request = Request::builder()
            .uri(path)
            .body(Body::empty())
            .expect("models request");
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
}
