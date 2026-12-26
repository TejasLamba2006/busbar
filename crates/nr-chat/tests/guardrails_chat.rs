//! Guardrails through the real chat route: every case goes in at `/chat/completions` and out of a
//! scripted upstream, so a tap that is not wired into the request path fails here.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Fixture, Reply, call, fixture, spawn_mock};
use futures::StreamExt;
use nr_db::SqlExt;
use nr_db::repo::GuardrailPolicy;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tower::ServiceExt;

const SECRET: &str = "sk-abcdefghijklmnopqrstuvwxyz0123456789";

fn policy(f: &Fixture, detectors: Value, action: &str) {
    f.repo
        .create_guardrail_policy(&GuardrailPolicy {
            id: "p-global".into(),
            tenant_id: "default".into(),
            scope: "global".into(),
            scope_id: String::new(),
            name: "global".into(),
            enabled: 1,
            config: json!({"detectors": detectors, "action": action}),
            created_at: String::new(),
            updated_at: String::new(),
            extra: Default::default(),
        })
        .expect("policy");
}

fn say(text: &str) -> Value {
    json!({"model": "deepseek/deepseek-chat", "messages": [{"role": "user", "content": text}]})
}

fn reply_text(body: &str) -> String {
    let value: Value = serde_json::from_str(body).expect("json body");
    value["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Waits for the async audit writer to land a row matching `want`.
async fn audit_rows(f: &Fixture, want: impl Fn(&nr_db::repo::GuardrailLog) -> bool) -> usize {
    for _ in 0..60 {
        let rows = f.repo.list_guardrail_logs(50).expect("logs");
        let hits = rows.iter().filter(|row| want(row)).count();
        if hits > 0 {
            return hits;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    0
}

struct Frame {
    text: &'static str,
    /// The upstream holds this frame back until the test releases it.
    gate: Option<Arc<Notify>>,
}

/// An upstream answering with an SSE stream whose frames arrive as separate chunks.
async fn spawn_sse(frames: Vec<Frame>) -> String {
    let frames = Arc::new(frames);
    let app = Router::new().fallback(move |_: Request<Body>| {
        let frames = frames.clone();
        async move {
            let body = Body::from_stream(async_stream::stream! {
                for frame in frames.iter() {
                    if let Some(gate) = &frame.gate {
                        gate.notified().await;
                    }
                    let chunk = format!(
                        "data: {}\n\n",
                        json!({"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"content":frame.text}}]})
                    );
                    yield Ok::<_, std::io::Error>(chunk);
                }
                yield Ok("data: [DONE]\n\n".to_owned());
            });
            axum::response::Response::builder()
                .header("content-type", "text/event-stream")
                .body(body)
                .expect("sse response")
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("sse server") });
    url
}

fn delta_text(stream_body: &str) -> String {
    stream_body
        .split("\n\n")
        .filter_map(|event| event.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .filter_map(|v| v["choices"][0]["delta"]["content"].as_str().map(str::to_owned))
        .collect()
}

fn stream_request() -> Value {
    json!({"model": "deepseek/deepseek-chat", "stream": true, "messages": [{"role": "user", "content": "hi"}]})
}

// go: internal/guardrails/middleware_test.go::TestInboundBlocksRequest
#[tokio::test]
async fn blocked_request_never_reaches_the_upstream() {
    let upstream = spawn_mock(|_, _| Reply::ok("fine")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    policy(&f, json!(["secrets"]), "block");
    let (status, _, body) = call(&f.app(), "/chat/completions", &say(&format!("key {SECRET}"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("blocked by a configured guardrail policy"), "{body}");
    assert!(!body.contains(SECRET));
    assert_eq!(upstream.hits(), 0);
    assert!(audit_rows(&f, |row| row.direction == "inbound" && row.action == "block").await > 0);
}

// go: internal/guardrails/middleware_test.go::TestInboundMasksRequest
#[tokio::test]
async fn masked_request_reaches_the_upstream_without_the_secret() {
    let upstream = spawn_mock(|_, _| Reply::ok("fine")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    policy(&f, json!(["secrets"]), "mask");
    let (status, _, body) = call(&f.app(), "/chat/completions", &say(&format!("key {SECRET}"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sent = upstream.bodies.lock()[0].to_string();
    assert!(!sent.contains(SECRET), "{sent}");
    assert!(sent.contains("[REDACTED]"), "{sent}");
    assert!(audit_rows(&f, |row| row.direction == "inbound" && row.action == "mask").await > 0);
}

#[tokio::test]
async fn secret_split_over_two_stream_chunks_is_masked() {
    let url = spawn_sse(vec![
        Frame { text: "the key is sk-abcdefghijklmn", gate: None },
        Frame { text: "opqrstuvwxyz0123456789 done", gate: None },
    ])
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &url);
    policy(&f, json!(["secrets"]), "mask");
    let (status, _, body) = call(&f.app(), "/chat/completions", &stream_request()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let text = delta_text(&body);
    assert!(!text.contains("abcdefghij") && !text.contains("opqrstuv"), "{text}");
    assert!(text.contains("[REDACTED]") && text.contains("done"), "{text}");
    assert!(body.contains("[DONE]"), "{body}");
    assert!(audit_rows(&f, |row| row.direction == "outbound" && row.action == "mask").await > 0);
}

#[tokio::test]
async fn blocked_stream_is_closed_in_the_clients_format() {
    let url = spawn_sse(vec![
        Frame { text: "the key is sk-abcdefghijklmn", gate: None },
        Frame { text: "opqrstuvwxyz0123456789 done", gate: None },
    ])
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &url);
    policy(&f, json!(["secrets"]), "block");
    let (_, _, body) = call(&f.app(), "/chat/completions", &stream_request()).await;
    assert!(!delta_text(&body).contains("abcdefghij"), "{body}");
    assert!(body.contains("\"finish_reason\":\"stop\"") && body.ends_with("data: [DONE]\n\n"), "{body}");
}

#[tokio::test]
async fn blocked_buffered_reply_becomes_a_451() {
    let upstream = spawn_mock(|_, _| Reply::ok(&format!("here: {SECRET}"))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    f.upstream_conn("deepseek", "c2", 1, &upstream.url);
    policy(&f, json!(["secrets"]), "block");
    // The request itself is clean; only the reply carries the secret.
    let (status, _, body) = call(&f.app(), "/chat/completions", &say("hello")).await;
    assert_eq!(status, StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, "{body}");
    assert!(body.contains("guardrail_error") && !body.contains(SECRET), "{body}");
    // A policy verdict is replayed on no other account.
    assert_eq!(upstream.hits(), 1);
    assert!(audit_rows(&f, |row| row.direction == "outbound" && row.action == "block").await > 0);
}

#[tokio::test]
async fn switch_off_leaves_request_and_reply_untouched() {
    let upstream = spawn_mock(|_, _| Reply::ok(&format!("echo {SECRET}"))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    policy(&f, json!(["secrets"]), "block");
    f.raw_settings(r#"{"guardrailsEnabled": false}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &say(&format!("key {SECRET}"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(reply_text(&body), format!("echo {SECRET}"));
    assert!(upstream.bodies.lock()[0].to_string().contains(SECRET));
}

/// Go wraps the handler in `middleware.RequestID`; the server does the same with its request-id
/// layer, which this fixture's bare router lacks.
fn with_request_id(app: Router) -> Router {
    app.layer(axum::middleware::from_fn(
        |mut request: Request<Body>, next: axum::middleware::Next| async move {
            request.headers_mut().insert(
                "x-request-id",
                axum::http::HeaderValue::from_static("req-0001"),
            );
            next.run(request).await
        },
    ))
}

// go: internal/handlers/chat/hooks_test.go::TestPreCallHookRejectStopsRequest
#[tokio::test]
async fn pre_hook_verdict_is_relayed_and_ends_the_turn() {
    let upstream = spawn_mock(|_, _| Reply::ok("fine")).await;
    let hook = spawn_mock(|_, _| Reply::json(403, r#"{"error":{"message":"not today"}}"#)).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    f.upstream_conn("deepseek", "c2", 1, &upstream.url);
    f.raw_settings(&json!({"preCallHooks": [{"url": format!("{}/pre", hook.url)}]}).to_string());
    let (status, _, body) = call(&with_request_id(f.app()), "/chat/completions", &say("hello")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body, r#"{"error":{"message":"not today"}}"#);
    assert_eq!(upstream.hits(), 0);
    assert_eq!(hook.hits(), 1, "the verdict is final: no second account re-asks the hook");
    let envelope = hook.bodies.lock()[0].clone();
    assert_eq!(envelope["stage"], "pre_call");
    assert_eq!(envelope["model"], "deepseek-chat");
    assert!(envelope["request_id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(envelope.get("api_key_id").is_some());
    assert!(envelope["body"].is_object());
    assert_eq!(envelope["body"]["model"], "deepseek-chat");
}

// go: internal/handlers/chat/hooks_test.go::TestPostCallHookMutationReachesClient
#[tokio::test]
async fn post_hook_rewrites_the_buffered_answer() {
    let upstream = spawn_mock(|_, _| Reply::ok("original")).await;
    let rewritten = Reply::ok("rewritten by hook").body;
    let hook = spawn_mock(move |_, _| Reply::json(200, &rewritten)).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    f.raw_settings(&json!({"postCallHooks": [{"url": format!("{}/post", hook.url)}]}).to_string());
    let (status, _, body) = call(&with_request_id(f.app()), "/chat/completions", &say("hello")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(reply_text(&body), "rewritten by hook");
    let envelope = hook.bodies.lock()[0].clone();
    assert_eq!(envelope["stage"], "post_call");
    assert_eq!(envelope["body"]["choices"][0]["message"]["content"], "original");
    assert!(envelope["request_id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(envelope.get("api_key_id").is_some());
}

// go: internal/handlers/chat/hooks_test.go::TestPreCallHookFailureBlockingStopsRequest
#[tokio::test]
async fn blocking_hook_failure_answers_503_without_parking_accounts() {
    let upstream = spawn_mock(|_, _| Reply::ok("fine")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    // Nothing listens on port 1.
    f.raw_settings(r#"{"preCallHooks": [{"url": "http://127.0.0.1:1/pre", "blocking": true, "timeoutMs": 500}]}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &say("hello")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body.contains("hook_error"), "{body}");
    assert_eq!(upstream.hits(), 0);
    assert!(!f.connection_data("c1").contains("rateLimitedUntil"));
}

#[tokio::test]
async fn response_schema_violation_is_blocked_by_a_json_schema_policy() {
    let upstream = spawn_mock(|_, _| Reply::ok(r#"{"age": 3}"#)).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    policy(&f, json!(["json_schema"]), "block");
    let mut request = say("who?");
    request["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "p", "schema": {
        "type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}
    }}});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, "{body}");
    assert!(audit_rows(&f, |row| row.detector == "json_schema" && row.direction == "outbound").await > 0);
}

#[tokio::test]
async fn response_schema_violation_without_a_policy_is_only_audited() {
    let upstream = spawn_mock(|_, _| Reply::ok(r#"{"age": 3}"#)).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    let mut request = say("who?");
    request["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "p", "schema": {
        "type": "object", "required": ["name"]
    }}});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(reply_text(&body), r#"{"age": 3}"#);
    assert!(audit_rows(&f, |row| row.detector == "json_schema" && row.action == "log_only").await > 0);
}

#[tokio::test]
async fn stream_without_policy_arrives_chunk_by_chunk() {
    let release = Arc::new(Notify::new());
    let url = spawn_sse(vec![
        Frame { text: "first", gate: None },
        Frame { text: "second", gate: Some(release.clone()) },
    ])
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &url);
    let response = f
        .app()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(stream_request().to_string()))
                .expect("request"),
        )
        .await
        .expect("route");
    let mut body = response.into_body().into_data_stream();
    // The upstream withholds its second frame until this one has been read: a router that
    // buffered the stream would never get here.
    let first = tokio::time::timeout(Duration::from_secs(5), body.next())
        .await
        .expect("first chunk before the upstream finished")
        .expect("chunk")
        .expect("ok");
    assert!(String::from_utf8_lossy(&first).contains("first"));
    release.notify_one();
    let mut rest = String::new();
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(5), body.next())
        .await
        .expect("rest of stream")
    {
        rest.push_str(&String::from_utf8_lossy(&chunk.expect("ok")));
    }
    assert!(rest.contains("second") && rest.contains("[DONE]"), "{rest}");
}

#[tokio::test]
async fn stored_request_detail_masks_a_pasted_credential() {
    let upstream = spawn_mock(|_, _| Reply::ok("fine")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c1", 0, &upstream.url);
    f.raw_settings(r#"{"observabilityEnabled": true, "observabilityMode": "all"}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &say(&format!("my key {SECRET}"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for _ in 0..60 {
        let stored: Option<String> = f
            .db
            .with(|c| {
                c.query_row("SELECT data FROM requestDetails LIMIT 1", [], |r| r.get(0))
                    .optional()
                    .db()
            })
            .expect("detail row");
        if let Some(row) = stored {
            assert!(!row.contains(SECRET), "{row}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no request detail row was written");
}
