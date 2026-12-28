mod common;

use axum::{Router, body::Body, http::Request};
use common::{Reply, fixture, spawn_mock};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn post(app: &Router, body: &Value, headers: &[(&str, &str)]) -> (u16, String, String) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/chat/completions")
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("route");
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await.expect("body");
    let cache = parts
        .headers
        .get("x-cache")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    (
        parts.status.as_u16(),
        cache,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

fn body(content: &str) -> Value {
    json!({"model":"deepseek/deepseek-chat","messages":[{"role":"user","content":content}]})
}

async fn armed(settings: &str) -> (common::Fixture, common::Mock) {
    let upstream = spawn_mock(|_, _| Reply::ok("fresh")).await;
    let f = fixture();
    f.upstream_conn(
        "deepseek",
        "conn-cache",
        1,
        &format!("{}/v1/chat/completions", upstream.url),
    );
    f.raw_settings(settings);
    (f, upstream)
}

// go: internal/handlers/chat/chat.go (semantic + exact prompt cache hooks)
#[tokio::test]
async fn identical_non_stream_request_is_served_from_each_cache_layer() {
    for settings in [
        r#"{"semanticCacheEnabled":true}"#,
        r#"{"promptCacheEnabled":true}"#,
    ] {
        let (f, upstream) = armed(settings).await;
        let app = f.app();
        let (status, cache, first) = post(&app, &body("hi"), &[]).await;
        assert_eq!((status, cache.as_str()), (200, ""), "{first}");
        let (status, cache, second) = post(&app, &body("hi"), &[]).await;
        assert_eq!((status, cache.as_str()), (200, "HIT"), "{settings}");
        assert_eq!(second, first);
        assert_eq!(upstream.hits(), 1, "{settings}");
        let (_, cache, _) = post(&app, &body("other"), &[]).await;
        assert_ne!(cache, "HIT", "different prompt must miss");
        assert_eq!(upstream.hits(), 2);
    }
}

#[tokio::test]
async fn caches_are_off_until_the_operator_arms_them() {
    let (f, upstream) = armed(r#"{}"#).await;
    let app = f.app();
    for _ in 0..2 {
        let (_, cache, _) = post(&app, &body("hi"), &[]).await;
        assert_ne!(cache, "HIT");
    }
    assert_eq!(upstream.hits(), 2);
}

#[tokio::test]
async fn semantic_cache_never_serves_another_session() {
    // Go's exact-prompt hash carries no session; only the semantic key does.
    let (f, upstream) = armed(r#"{"semanticCacheEnabled":true}"#).await;
    let app = f.app();
    post(&app, &body("hi"), &[("x-session-id", "s1")]).await;
    let (_, cache, _) = post(&app, &body("hi"), &[("x-session-id", "s2")]).await;
    assert_ne!(cache, "HIT");
    let (_, cache, _) = post(&app, &body("hi"), &[("x-session-id", "s1")]).await;
    assert_eq!(cache, "HIT");
    assert_eq!(upstream.hits(), 2);
}

#[tokio::test]
async fn cache_control_headers_narrow_both_layers() {
    for settings in [r#"{"semanticCacheEnabled":true}"#, r#"{"promptCacheEnabled":true}"#] {
        let (f, upstream) = armed(settings).await;
        let app = f.app();
        post(&app, &body("hi"), &[]).await;
        // Bypass skips the lookup; the fresh answer still stores.
        let (_, cache, _) = post(&app, &body("hi"), &[("x-busbar-cache", "bypass")]).await;
        assert_ne!(cache, "HIT", "{settings}");
        assert_eq!(upstream.hits(), 2, "{settings}");
        // no-store answers are not kept.
        post(&app, &body("fresh"), &[("x-busbar-cache", "no-store")]).await;
        let (_, cache, _) = post(&app, &body("fresh"), &[]).await;
        assert_ne!(cache, "HIT", "{settings}");
        assert_eq!(upstream.hits(), 4, "{settings}");
    }
}

#[tokio::test]
async fn provider_preferences_are_part_of_both_cache_keys() {
    let (f, upstream) = armed(r#"{"semanticCacheEnabled":true,"promptCacheEnabled":true}"#).await;
    let app = f.app();
    let steered = |ignore: &str| {
        let mut request = body("hi");
        request["provider"] = json!({"ignore": [ignore]});
        request
    };
    post(&app, &steered("groq"), &[]).await;
    let (_, cache, _) = post(&app, &steered("openai"), &[]).await;
    assert_ne!(cache, "HIT", "a different steer must not read the first entry");
    assert_eq!(upstream.hits(), 2);
    let (_, cache, _) = post(&app, &steered("groq"), &[]).await;
    assert_eq!(cache, "HIT");
    assert_eq!(upstream.hits(), 2);
}

#[tokio::test]
async fn a_stream_request_never_reads_a_stored_json_answer() {
    const SSE: &str = "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"live\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let upstream = spawn_mock(|_, body| {
        if body["stream"] == true {
            Reply::json(200, SSE).header("content-type", "text/event-stream")
        } else {
            Reply::ok("fresh")
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-cache", 1, &format!("{}/v1/chat/completions", upstream.url));
    f.raw_settings(r#"{"semanticCacheEnabled":true,"promptCacheEnabled":true}"#);
    let app = f.app();
    post(&app, &body("hi"), &[]).await;
    let mut streamed = body("hi");
    streamed["stream"] = json!(true);
    let (status, cache, reply) = post(&app, &streamed, &[]).await;
    assert_eq!((status, cache.as_str()), (200, ""), "{reply}");
    assert!(reply.starts_with("data:") && reply.contains("live"), "{reply}");
    let (_, cache, reply) = post(&app, &body("hi"), &[]).await;
    assert_eq!(cache, "HIT");
    assert!(reply.starts_with('{') && reply.contains("fresh"), "{reply}");
    assert_eq!(upstream.hits(), 2);
}
