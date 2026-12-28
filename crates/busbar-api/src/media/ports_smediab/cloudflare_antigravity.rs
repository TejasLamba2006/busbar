//! Ports for Antigravity search and Cloudflare image Go tests.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    routing::any,
};
use serde_json::{Value, json};
use super::support::{capture_with, canned, last_cap, Caps};
use crate::media::{
    guard::test_override,
    images::routes as image_routes,
    search::routes as search_routes,
    test_support::{call as drive, seed_connection, serve},
};

#[derive(Clone, Debug)]
struct Observed {
    path: String,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

type Seen = Caps;

async fn capture(statuses: Vec<(StatusCode, &'static str)>) -> (String, Seen) {
    let statuses = Arc::new(Mutex::new(VecDeque::from(statuses)));
    let (app, seen) = capture_with(move |_| {
        let (status, body) = statuses.lock().unwrap().pop_front().unwrap_or((StatusCode::OK, "{}"));
        canned(status.as_u16(), "application/json", body)
    });
    (format!("http://{}", serve(app).await), seen)
}

fn last_seen(seen: &Seen) -> Observed {
    let cap = last_cap(seen);
    Observed { path: cap.path, headers: cap.headers, body: cap.body }
}

fn header<'a>(seen: &'a Observed, name: &str) -> &'a str {
    seen.headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default()
}

fn post_request(path: &str, body: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut request = Request::builder().method("POST").uri(path).header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(Body::from(body.to_owned())).unwrap()
}

fn media_client_routes() -> Router<crate::ApiState> {
    search_routes().merge(image_routes())
}

// go: internal/handlers/media/antigravity_search_test.go::TestHandleSearch_Antigravity
#[tokio::test]
async fn antigravity_search_returns_grounded_answer_and_ordered_envelope() {
    let _private = test_override::force(true);
    let (base, seen) = capture(vec![(StatusCode::OK, r#"{"response":{"candidates":[{"content":{"parts":[{"text":"The field is evolving rapidly."}]},"groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://example.com/ai-news","title":"AI news"}}],"groundingSupports":[{"segment":{"text":"evolving rapidly","startIndex":14,"endIndex":30},"groundingChunkIndices":[0]}]}}]}}"#)]).await;
    let (_dir, state) = crate::media::test_support::state();
    seed_connection(&state, "ag-search-success", "antigravity", "oauth", 1, json!({"apiKey":"ag-token","projectId":"test-project","baseUrl":base}));
    let request = post_request("/v1/search", r#"{"model":"antigravity/search","query":"latest AI news"}"#, &[]);
    let (status, _, bytes) = drive(media_client_routes(), &state, request).await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["results"].as_array().unwrap().len(), 1);
    assert_eq!(value["results"][0]["url"], "https://example.com/ai-news");
    assert_eq!(value["provider"], "antigravity");
    assert_eq!(value["query"], "latest AI news");
    assert_eq!(value["results"][0]["position"], 1);
    assert_eq!(value["results"][0]["citation"]["provider"], "antigravity");
    assert!(!value["results"][0]["citation"]["retrieved_at"].as_str().unwrap().is_empty());
    assert!(value["answer"]["text"].as_str().unwrap().contains("evolving rapidly"));
    assert_eq!(value["answer"]["source"], "antigravity");
    assert!(value["metrics"]["response_time_ms"].as_i64().unwrap() >= 0);
    assert!(value["metrics"]["upstream_latency_ms"].as_i64().unwrap() >= 0);
    let raw = String::from_utf8(bytes).unwrap();
    let positions = ["\"provider\"", "\"query\"", "\"results\"", "\"answer\"", "\"usage\"", "\"metrics\"", "\"errors\""]
        .map(|key| raw.find(key).unwrap());
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "top-level key order mismatch: {raw}");
    assert_eq!(last_cap(&seen).header("authorization"), "Bearer ag-token");
    let request = last_seen(&seen);
    assert_eq!(request.path, "/v1internal:generateContent");
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["requestType"], "search");
    assert_eq!(body["project"], "test-project");
    assert!(body["request"]["tools"][0]["googleSearch"].is_object());
    assert_eq!(value["usage"]["queries_used"], 1);
    assert_eq!(value["results"][0]["title"], "AI news");
    assert_eq!(value["results"][0]["citation"]["rank"], 1);
    assert_eq!(value["answer"]["model"], "gemini-2.5-flash");
    assert_eq!(header(&request, "user-agent"), busbar_providers::antigravity_profile::ANTIGRAVITY_CLI_USER_AGENT);
    assert_eq!(body["request"]["contents"][0]["parts"][0]["text"], "latest AI news");
}

// go: internal/handlers/media/antigravity_search_failover_test.go::TestHandleSearch_AntigravityFailoverOnValidationRequired
#[tokio::test]
async fn antigravity_search_failover_validation_locks_only_search_lane() {
    let _private = test_override::force(true);
    let (base, seen) = capture(vec![
        (StatusCode::FORBIDDEN, r#"{"error":{"code":403,"message":"Verify your account to continue.","status":"PERMISSION_DENIED","details":[{"reason":"VALIDATION_REQUIRED"}]}}"#),
        (StatusCode::OK, r#"{"response":{"candidates":[{"content":{"parts":[{"text":"ok"}]},"groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://example.com/x","title":"X"}}],"groundingSupports":[]}}]}}"#),
    ]).await;
    let (_dir, state) = crate::media::test_support::state();
    for (id, priority) in [("ag-validation-1", 1), ("ag-validation-2", 2)] {
        seed_connection(&state, id, "antigravity", "oauth", priority, json!({"apiKey":format!("token-{id}"),"projectId":"project","baseUrl":base}));
    }
    let request = post_request("/v1/search", r#"{"model":"ag","query":"latest AI news"}"#, &[]);
    let (status, _, _) = drive(media_client_routes(), &state, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(super::support::caps_len(&seen), 2);
    assert!(state.repo.is_connection_model_locked("ag-validation-1", "websearch:antigravity").unwrap());
    assert!(!state.repo.is_connection_model_locked("ag-validation-1", "gemini-2.5-flash").unwrap());
}

// go: internal/handlers/media/antigravity_search_failover_test.go::TestHandleSearch_XquikFailover
#[tokio::test]
async fn xquik_search_failover_returns_results_and_locks_first_account() {
    let (base, seen) = capture(vec![
        (StatusCode::TOO_MANY_REQUESTS, r#"{"error":"rate limited"}"#),
        (StatusCode::OK, r#"{"tweets":[{"id":"1","text":"hi","createdAt":"2026-01-01T00:00:00Z"}],"has_next_page":false,"next_cursor":""}"#),
    ]).await;
    let (_dir, state) = crate::media::test_support::state();
    for (id, priority) in [("xq-failover-1", 1), ("xq-failover-2", 2)] {
        seed_connection(&state, id, "xquik", "apikey", priority, json!({"apiKey":format!("key-{id}"),"baseUrl":base}));
    }
    let request = post_request("/v1/search", r#"{"model":"xquik","query":"hello","max_results":5}"#, &[]);
    let (status, _, bytes) = drive(media_client_routes(), &state, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(super::support::caps_len(&seen), 2);
    assert_eq!(last_cap(&seen).header("x-api-key"), "key-xq-failover-2");
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["results"].as_array().unwrap().len(), 1);
    assert!(value.get("answer").is_some());
    assert!(value["metrics"]["response_time_ms"].is_number());
    assert!(value["metrics"]["upstream_latency_ms"].is_number());
    assert!(state.repo.is_connection_model_locked("xq-failover-1", "websearch:xquik").unwrap());
}

// go: internal/handlers/media/antigravity_search_failover_test.go::TestHandleSearch_AntigravityHonorsPinnedConnectionHeader
#[tokio::test]
async fn antigravity_search_respects_pinned_connection_for_success_and_429() {
    let (upstream, seen) = capture_with(|cap| match cap.header("authorization").as_str() {
        "Bearer ag-token-ag-pinned-1" => canned(429, "application/json", r#"{"error":{"code":429,"message":"rate limited"}}"#),
        "Bearer ag-token-ag-pinned-2" => canned(200, "application/json", r#"{"response":{"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}}"#),
        _ => canned(401, "application/json", "unauthorized"),
    });
    let base = format!("http://{}", serve(upstream).await);
    let (_dir, state) = crate::media::test_support::state();
    for (id, priority) in [("ag-pinned-1", 1), ("ag-pinned-2", 2)] {
        seed_connection(&state, id, "antigravity", "oauth", priority, json!({"apiKey":format!("ag-token-{id}"),"projectId":"project","baseUrl":base}));
    }
    let (success, _, _) = drive(media_client_routes(), &state, post_request("/v1/search", r#"{"model":"ag","query":"test"}"#, &[("x-connection-id", "ag-pinned-2")])).await;
    assert_eq!(success, StatusCode::OK);
    let (failure, _, _) = drive(media_client_routes(), &state, post_request("/v1/search", r#"{"model":"ag","query":"test"}"#, &[("x-connection-id", "ag-pinned-1")])).await;
    assert_eq!(failure, StatusCode::TOO_MANY_REQUESTS);
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].header("authorization"), "Bearer ag-token-ag-pinned-2");
    assert_eq!(requests[1].header("authorization"), "Bearer ag-token-ag-pinned-1");
}

// go: internal/handlers/media/antigravity_search_failover_test.go::TestHandleSearch_XquikHonorsPinnedConnectionHeader
#[tokio::test]
async fn xquik_search_respects_pinned_connection_for_success_and_429() {
    let (upstream, seen) = capture_with(|cap| match cap.header("x-api-key").as_str() {
        "k-xq-pinned-1" => canned(429, "application/json", r#"{"error":"rate limited"}"#),
        "k-xq-pinned-2" => canned(200, "application/json", r#"{"tweets":[{"id":"1","text":"hi","createdAt":"2026-01-01T00:00:00Z"}],"has_next_page":false,"next_cursor":""}"#),
        _ => canned(401, "application/json", "unauthorized"),
    });
    let base = format!("http://{}", serve(upstream).await);
    let (_dir, state) = crate::media::test_support::state();
    for (id, priority) in [("xq-pinned-1", 1), ("xq-pinned-2", 2)] {
        seed_connection(&state, id, "xquik", "apikey", priority, json!({"apiKey":format!("k-{id}"),"baseUrl":base}));
    }
    let (success, _, _) = drive(media_client_routes(), &state, post_request("/v1/search", r#"{"model":"xquik","query":"hello","max_results":5}"#, &[("x-connection-id", "xq-pinned-2")])).await;
    assert_eq!(success, StatusCode::OK);
    let (failure, _, _) = drive(media_client_routes(), &state, post_request("/v1/search", r#"{"model":"xquik","query":"hello","max_results":5}"#, &[("x-connection-id", "xq-pinned-1")])).await;
    assert_eq!(failure, StatusCode::TOO_MANY_REQUESTS);
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].header("x-api-key"), "k-xq-pinned-2");
    assert_eq!(requests[1].header("x-api-key"), "k-xq-pinned-1");
}

// go: internal/handlers/media/antigravity_search_failover_test.go::TestHandleSearch_RotatesPastEmptyAPIKeyConnection
#[tokio::test]
async fn xquik_search_rotates_past_empty_api_key_connection() {
    let (base, seen) = capture(vec![(StatusCode::OK, r#"{"tweets":[{"id":"1","text":"ok","createdAt":"2026-01-01T00:00:00Z"}],"has_next_page":false,"next_cursor":""}"#)]).await;
    let (_dir, state) = crate::media::test_support::state();
    seed_connection(&state, "xq-empty-key", "xquik", "apikey", 1, json!({"baseUrl":base}));
    seed_connection(&state, "xq-valid-key", "xquik", "apikey", 2, json!({"apiKey":"k-valid","baseUrl":base}));
    let request = post_request("/v1/search", r#"{"model":"xquik","query":"hello","max_results":5}"#, &[]);
    let (status, _, bytes) = drive(media_client_routes(), &state, request).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    let request = last_cap(&seen);
    assert_eq!(super::support::caps_len(&seen), 1);
    assert_eq!(request.header("x-api-key"), "k-valid");
}

// go: internal/handlers/media/antigravity_image_test.go::TestHandleImage_Antigravity
#[tokio::test]
async fn antigravity_image_sends_cli_profile_and_returns_image() {
    let (_dir, state) = crate::media::test_support::state();
    let (base, seen) = capture(vec![(StatusCode::OK, r#"{"response":{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="}}]}}]}}"#)]).await;
    seed_connection(&state, "ag-image-success", "antigravity", "oauth", 1, json!({"apiKey":"ag-token-img-123","projectId":"test-image-proj","baseUrl":base}));
    let request = post_request("/images/generations", r#"{"model":"antigravity/gemini-3.1-flash-image","prompt":"A cute cat wearing a hat","n":1,"size":"auto"}"#, &[]);
    let (status, _, bytes) = drive(image_routes(), &state, request).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["data"].as_array().unwrap().len(), 1);
    assert!(value["data"][0]["b64_json"].as_str().unwrap().starts_with("iVBORw0KGgo"));
    let request = last_seen(&seen);
    assert_eq!(request.path, "/v1internal:generateContent");
    assert_eq!(header(&request, "authorization"), "Bearer ag-token-img-123");
    assert_eq!(header(&request, "x-client-version"), "1.5.9");
    assert_eq!(header(&request, "user-agent"), "antigravity/cli/1.5.9 (aidev_client; os_type=windows; arch=amd64; cl=1021519450; auth_method=consumer)");
    let payload: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(payload["project"], "test-image-proj");
    assert_eq!(payload["requestType"], "image_gen");
    assert_eq!(payload["request"]["contents"][0]["parts"][0]["text"], "A cute cat wearing a hat");
}


// A retryable failure parks the account's image model (clean and requested name) so the next
// request skips it, and a pinned request still reaches the parked account (Go
// `tryAntigravityImageConn`).
#[tokio::test]
async fn antigravity_image_locks_failed_account_and_next_request_skips_it() {
    let png = r#"{"response":{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png","data":"iVBORw0KGgo="}}]}}]}}"#;
    let (base, seen) = capture(vec![
        (StatusCode::TOO_MANY_REQUESTS, r#"{"error":{"code":429,"message":"quota exceeded"}}"#),
        (StatusCode::OK, png),
        (StatusCode::OK, png),
    ]).await;
    let (_dir, state) = crate::media::test_support::state();
    for (id, priority) in [("ag-lock-1", 1), ("ag-lock-2", 2)] {
        seed_connection(&state, id, "antigravity", "oauth", priority, json!({"apiKey":format!("ag-tok-{id}"),"projectId":"p","baseUrl":base}));
    }
    let body = r#"{"model":"antigravity/gemini-3.1-flash-image","prompt":"cat","size":"1024x1024"}"#;
    let (status, _, _) = drive(image_routes(), &state, post_request("/images/generations", body, &[])).await;
    assert_eq!(status, StatusCode::OK);
    assert!(state.repo.is_connection_model_locked("ag-lock-1", "gemini-3.1-flash-image").unwrap());
    assert!(state.repo.is_connection_model_locked("ag-lock-1", "antigravity/gemini-3.1-flash-image").unwrap());
    let first = last_seen(&seen);
    let payload: Value = serde_json::from_slice(&first.body).unwrap();
    assert_eq!(payload["request"]["generationConfig"]["imageConfig"]["aspectRatio"], "1:1");
    let (status, _, _) = drive(image_routes(), &state, post_request("/images/generations", body, &[])).await;
    assert_eq!(status, StatusCode::OK);
    let hits = seen.lock().unwrap();
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[2].header("authorization"), "Bearer ag-tok-ag-lock-2");
}

type CancellationState = (
    Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
    Arc<std::sync::atomic::AtomicUsize>,
);

async fn cancellation_server() -> (
    String,
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let started = Arc::new(Mutex::new(Some(started_tx)));
    let release = Arc::new(Mutex::new(Some(release_rx)));
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/{*path}",
            any(move |State((started, release, hits)): State<CancellationState>| {
                let started = started.clone();
                let release = release.clone();
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if let Some(started) = started.lock().unwrap().take() {
                        let _ = started.send(());
                    }
                    let release = release.lock().unwrap().take();
                    if let Some(release) = release {
                        let _ = release.await;
                    }
                    (StatusCode::TOO_MANY_REQUESTS, r#"{"error":{"code":429,"message":"quota exceeded"}}"#)
                }
            }),
        )
        .with_state((started, release, hits.clone()));
    (format!("http://{}", serve(app).await), started_rx, release_tx, hits)
}
// go: internal/handlers/media/antigravity_image_test.go::TestHandleImage_AntigravityStopsOnNonRetryable400AndContextCancel
#[tokio::test]
async fn antigravity_image_stops_on_non_retryable_error_and_cancelled_context() {
    let (base, seen) = capture(vec![
        (StatusCode::BAD_REQUEST, r#"{"error":{"code":400,"message":"invalid prompt"}}"#),
        (StatusCode::TOO_MANY_REQUESTS, r#"{"error":{"code":429,"message":"quota exceeded"}}"#),
        (StatusCode::OK, r#"{"response":{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="}}]}}]}}"#),
    ]).await;
    let (_dir, state) = crate::media::test_support::state();
    for (id, priority) in [("ag-image-stop-1", 1), ("ag-image-stop-2", 2)] {
        seed_connection(&state, id, "antigravity", "oauth", priority, json!({"apiKey":format!("ag-tok-{id}"),"projectId":"test-image-proj","baseUrl":base}));
    }
    let (status, _, _) = drive(image_routes(), &state, post_request("/images/generations", r#"{"model":"antigravity/gemini-3.1-flash-image","prompt":"cat","n":1,"size":"auto"}"#, &[])).await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(super::support::caps_len(&seen), 1);
    assert_eq!(last_cap(&seen).header("authorization"), "Bearer ag-tok-ag-image-stop-1");

    let png = r#"{"response":{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png","data":"iVBORw0KGgo="}}]}}]}}"#;
    let (retry_base, retry_seen) = capture(vec![
        (StatusCode::TOO_MANY_REQUESTS, r#"{"error":{"code":429,"message":"quota exceeded"}}"#),
        (StatusCode::OK, png),
    ]).await;
    let (_retry_dir, retry_state) = crate::media::test_support::state();
    for (id, priority) in [("ag-image-retry-1", 1), ("ag-image-retry-2", 2)] {
        seed_connection(&retry_state, id, "antigravity", "oauth", priority, json!({"apiKey":format!("ag-tok-{id}"),"projectId":"test-image-proj","baseUrl":retry_base}));
    }
    let (status, _, bytes) = drive(image_routes(), &retry_state, post_request("/images/generations", r#"{"model":"antigravity/gemini-3.1-flash-image","prompt":"cat","n":1,"size":"auto"}"#, &[])).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    {
        let hits = retry_seen.lock().unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].header("authorization"), "Bearer ag-tok-ag-image-retry-1");
        assert_eq!(hits[1].header("authorization"), "Bearer ag-tok-ag-image-retry-2");
    }

    let (cancel_base, started, release, hits) = cancellation_server().await;
    let (_cancel_dir, cancel_state) = crate::media::test_support::state();
    for (id, priority) in [("ag-image-cancel-1", 1), ("ag-image-cancel-2", 2)] {
        seed_connection(&cancel_state, id, "antigravity", "oauth", priority, json!({"apiKey":format!("ag-tok-{id}"),"projectId":"test-image-proj","baseUrl":cancel_base}));
    }
    let request = post_request("/images/generations", r#"{"model":"antigravity/gemini-3.1-flash-image","prompt":"cat","n":1,"size":"auto"}"#, &[]);
    let routes = image_routes();
    let request_state = cancel_state.clone();
    let task = tokio::spawn(async move { drive(routes, &request_state, request).await });
    started.await.unwrap();
    task.abort();
    let _ = task.await;
    let _ = release.send(());
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}
