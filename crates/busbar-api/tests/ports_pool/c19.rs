//! Go `ollama_tags_test.go`, `search_lock_scope_test.go` and the redirect cases of
//! `search_ssrf_test.go`, through the engine router.
//!
//! The Netlify, Pi, Hermes, Ollama-TTS and resolver ports sit beside the private code they check
//! (`tools_netlify_test.rs`, `tools_pi_test.rs`, `tools_hermes_ports.rs`, `ports_c19.rs`).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response as AxumResponse,
    routing::any,
};
use busbar_api::ApiState;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::support::{Resp, state};

/// Loopback upstream: `reply` builds each response; `hits` counts requests.
async fn upstream(
    reply: impl Fn() -> AxumResponse + Clone + Send + Sync + 'static,
) -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = Router::new().fallback(any(move || {
        let counter = counter.clone();
        let reply = reply.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            reply()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    (url, hits)
}

fn seed(state: &ApiState, id: &str, provider: &str, auth_type: &str, data: Value) {
    state
        .repo
        .create_provider_connection(id, provider, auth_type, id, Some(1), data.as_object().unwrap())
        .unwrap();
}

async fn engine(state: &ApiState, method: &str, path: &str, body: &str) -> Resp {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = busbar_api::routes()
        .engine
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Resp {
        status,
        headers,
        bytes,
    }
}

// go: internal/handlers/media/ollama_tags_test.go::TestHandleOllamaTagsListsTheRoutableModels
#[tokio::test]
async fn ollama_tags_lists_the_routable_models() {
    let (_file, state) = state();
    let resp = engine(&state, "GET", "/api/tags", "").await;
    assert_eq!(resp.status, StatusCode::OK);
    // Browser-based Ollama clients preflight; a response without CORS fails on a healthy gateway.
    assert_eq!(resp.headers["access-control-allow-origin"], "*");
    let body = resp.json();
    let models = body["models"].as_array().expect("models array");
    assert!(!models.is_empty(), "no models listed");
    // `name` and `model` are both read by Ollama clients, on different paths.
    for model in models {
        assert!(
            model["name"].as_str().is_some_and(|name| !name.is_empty())
                && model["model"].as_str().is_some_and(|name| !name.is_empty()),
            "entry {model} has an empty name or model"
        );
        assert_eq!(model["details"]["format"], "gguf", "{}", model["name"]);
    }
}

// go: internal/handlers/media/search_lock_scope_test.go::TestSearchFailureLockIsScopedToTheSearchLane
#[tokio::test]
async fn search_failure_lock_is_scoped_to_the_search_lane() {
    let (url, _hits) = upstream(|| {
        AxumResponse::builder()
            .status(429)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"error":{"code":429,"message":"rate limited"}}"#))
            .unwrap()
    })
    .await;
    let (_file, state) = state();
    // One connection only: with two, the chat availability check would pass even with the
    // shared model parked, and the test would miss the bug.
    seed(
        &state,
        "conn-ag-1",
        "antigravity",
        "oauth",
        json!({"apiKey": "ag-token-conn-ag-1", "projectId": "test-project-id", "baseUrl": url}),
    );

    let resp = engine(&state, "POST", "/v1/search", r#"{"model":"ag","query":"latest AI news"}"#).await;
    assert_eq!(resp.status, StatusCode::TOO_MANY_REQUESTS, "{}", resp.text());

    const CHAT_MODEL: &str = "gemini-2.5-flash";
    assert!(
        state.repo.is_connection_model_locked("conn-ag-1", "websearch:antigravity").unwrap(),
        "expected the failure lock under websearch:antigravity"
    );
    assert!(
        !state.repo.is_connection_model_locked("conn-ag-1", CHAT_MODEL).unwrap(),
        "a SEARCH failure must not park the shared chat model"
    );
    assert!(
        state.repo.is_provider_available("antigravity", CHAT_MODEL, None).unwrap(),
        "antigravity/{CHAT_MODEL} reads unavailable after a search failure"
    );
}

/// A tavily search endpoint answering 302 to an address on a second loopback server the test owns.
async fn redirecting_tavily(state: &ApiState) -> Arc<AtomicUsize> {
    let (private, private_hits) = upstream(|| {
        AxumResponse::new(Body::from(r#"{"results":[{"title":"internal admin"}]}"#))
    })
    .await;
    let location = format!("{private}/admin");
    let (search, _) = upstream(move || {
        AxumResponse::builder()
            .status(302)
            .header("location", location.clone())
            .body(Body::empty())
            .unwrap()
    })
    .await;
    seed(
        state,
        "conn-tavily",
        "tavily",
        "apikey",
        json!({"apiKey": "tvly-test-key", "baseUrl": search}),
    );
    private_hits
}

// go: internal/handlers/media/search_ssrf_test.go::TestResolveSearchURL_RedirectToPrivateRefused
#[tokio::test]
async fn search_redirect_to_private_is_refused() {
    let (_file, state) = state();
    let private_hits = redirecting_tavily(&state).await;

    let resp = engine(
        &state,
        "POST",
        "/v1/search",
        r#"{"model":"tavily/search","query":"internal admin"}"#,
    )
    .await;
    assert_eq!(
        private_hits.load(Ordering::SeqCst),
        0,
        "redirect to private address was followed; body: {}",
        resp.text()
    );
    assert_ne!(resp.status, StatusCode::OK, "expected the redirect to be refused: {}", resp.text());
}

// go: internal/handlers/media/search_ssrf_test.go::TestResolveSearchURL_ComboRedirectToPrivateRefused
#[tokio::test]
async fn search_combo_redirect_to_private_is_refused() {
    let (_file, state) = state();
    let private_hits = redirecting_tavily(&state).await;
    state
        .repo
        .create_combo(
            "search-combo",
            "search-combo",
            Some("webSearch"),
            r#"["tavily/search"]"#,
            "",
            "fallback",
        )
        .unwrap();

    let resp = engine(
        &state,
        "POST",
        "/v1/search",
        r#"{"model":"search-combo","query":"internal admin"}"#,
    )
    .await;
    assert_eq!(
        private_hits.load(Ordering::SeqCst),
        0,
        "combo redirect to private address was followed; body: {}",
        resp.text()
    );
    assert_eq!(resp.status, StatusCode::BAD_GATEWAY, "{}", resp.text());
}
