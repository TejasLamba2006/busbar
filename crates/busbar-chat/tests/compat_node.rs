use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Request, StatusCode},
    response::IntoResponse,
    routing::post,
};
use busbar_chat::{ChatState, routes};
use busbar_db::{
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
    let sent = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    if sent["stream"] == true {
        assert_eq!(sent["stream_options"]["include_usage"], true, "{sent}");
        return ([("content-type", "text/event-stream")], "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n").into_response();
    }
    axum::Json(json!({"id":"c1","object":"chat.completion","model":"mock-model","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}})).into_response()
}

async fn responses_lane(State(seen): State<Arc<Seen>>, axum::Json(body): axum::Json<Value>) -> axum::response::Response {
    seen.paths.lock().push("/v1/responses".into());
    assert!(body.get("input").is_some() && body.get("messages").is_none(), "{body}");
    assert_eq!(body["tools"][0]["name"], "get_time", "{body}");
    assert!(body.get("temperature").is_none(), "{body}");
    assert_eq!(body["tool_choice"], json!({"type":"function","name":"get_time"}), "{body}");
    let item = json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"get_time","arguments":"{\"tz\":\"UTC\"}","status":"completed"});
    let done = json!({"id":"r1","object":"response","status":"completed","model":"gpt-6-luna","output":[item],"usage":{"input_tokens":3,"output_tokens":5,"total_tokens":8}});
    if body["stream"] != true {
        return axum::Json(done).into_response();
    }
    let mut started = item.clone();
    started["arguments"] = json!("");
    let events = [
        json!({"type":"response.created","response":{"id":"r1","model":"gpt-6-luna","output":[]}}),
        json!({"type":"response.output_item.added","output_index":0,"item":started}),
        json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":"{\"tz\":\"UTC\"}"}),
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        json!({"type":"response.completed","response":done}),
    ];
    let sse: String = events
        .iter()
        .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
        .collect();
    ([("content-type", "text/event-stream")], sse).into_response()
}

async fn mock(seen: Arc<Seen>) -> String {
    let router = Router::new()
        .route("/v1/chat/completions", post(chat_lane))
        .route("/radeon/api/v1/chat/completions", post(chat_lane))
        .route("/v1/responses", post(responses_lane))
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

// Busbar `needsResponsesForTools`: gpt-5.4+ refuses function tools on Chat Completions.
#[tokio::test]
async fn gpt_tool_requests_use_the_nodes_responses_endpoint() {
    let seen = Arc::new(Seen::default());
    let base = mock(seen.clone()).await;
    let (_file, repo, app) = app();
    repo.create_provider_node(
        "openai-compatible-chat-luna",
        Some("openai-compatible"),
        Some("luna"),
        &obj(json!({"prefix":"personal","apiType":"chat","baseUrl":format!("{base}/v1")})),
    )
    .expect("node");
    repo.create_provider_connection(
        "conn-luna",
        "openai-compatible-chat-luna",
        "apikey",
        "luna",
        Some(1),
        &obj(json!({"apiKey":"sk-mock-key","allowPrivateNetworking":true})),
    )
    .expect("connection");
    let messages = json!([{"role":"user","content":"time?"}]);
    let schema = json!({"type":"object","properties":{"tz":{"type":"string"}}});
    let chat_tools = json!([{"type":"function","function":{"name":"get_time","parameters":schema}}]);
    let claude_tools = json!([{"name":"get_time","input_schema":schema}]);

    for stream in [false, true] {
        for (path, tools, choice, marker) in [
            ("/chat/completions", &chat_tools, json!({"type":"function","function":{"name":"get_time"}}), "tool_calls"),
            ("/messages", &claude_tools, json!({"type":"tool","name":"get_time"}), "tool_use"),
        ] {
            let request = json!({"model":"personal/gpt-6-luna","max_tokens":100,"temperature":0,"stream":stream,"messages":messages,"tools":tools,"tool_choice":choice});
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("content-type", "application/json")
                        .body(Body::from(request.to_string()))
                        .expect("request"),
                )
                .await
                .expect("route");
            let status = response.status();
            let body = to_bytes(response.into_body(), 1 << 20).await.expect("body");
            let body = String::from_utf8_lossy(&body);
            assert_eq!(status, StatusCode::OK, "{path} stream={stream}: {body}");
            for want in [marker, "get_time", "UTC"] {
                assert!(body.contains(want), "{path} stream={stream} lacks {want}: {body}");
            }
        }
    }
    assert_eq!(*seen.paths.lock(), ["/v1/responses"; 4]);

    // Without tools, and for an older model with them, Chat Completions still serves the request.
    for (model, tools) in [("personal/gpt-6-luna", json!([])), ("personal/gpt-5.1", chat_tools)] {
        let (status, body) = post_chat(&app, json!({"model":model,"messages":messages,"tools":tools})).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert_eq!(seen.paths.lock().last().map(String::as_str), Some("/v1/chat/completions"), "{model}");
    }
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
