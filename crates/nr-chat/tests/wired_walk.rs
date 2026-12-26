//! Routing tags, the per-model cap of custom nodes and the route headers, through the real routes.

mod common;

use axum::http::StatusCode;
use common::{Fixture, Reply, call, chat, fixture, spawn_mock};
use serde_json::{Value, json};

fn tagged(f: &Fixture, id: &str, priority: i64, url: &str, tags: Value) {
    let data = json!({"apiKey": format!("sk-{id}"), "baseUrl": url, "allowPrivateNetworking": true,
        "providerSpecificData": {"tags": tags}});
    f.insert_conn("deepseek", id, priority, &data.to_string());
}

#[tokio::test]
async fn request_tags_pick_the_account() {
    let up = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    tagged(&f, "conn-us", 1, &up.url, json!(["us", "cheap"]));
    tagged(&f, "conn-eu", 2, &up.url, json!("EU, cheap"));
    tagged(&f, "conn-plain", 3, &up.url, Value::Null);
    let app = f.app();
    for (metadata, want) in [
        (json!({}), Some("conn-us")),
        (json!({"tags": "eu"}), Some("conn-eu")),
        (json!({"tags": ["eu", "us"], "tag_match_mode": "any"}), Some("conn-us")),
        (json!({"tags": ["eu", "cheap"], "tag_match_mode": "all"}), Some("conn-eu")),
        (json!({"tags": "jp"}), None),
    ] {
        up.headers.lock().clear();
        let mut request = chat("deepseek/deepseek-chat");
        request["metadata"] = metadata.clone();
        let (status, _, body) = call(&app, "/chat/completions", &request).await;
        let sent = up.headers.lock().first().and_then(|h| h.get("authorization").cloned());
        assert_eq!(sent, want.map(|id| format!("Bearer sk-{id}")), "{metadata}");
        assert_eq!(status == StatusCode::OK, want.is_some(), "{metadata}: {body}");
        if want.is_none() {
            assert!(body.contains("routing tags jp"), "{body}");
        }
    }
}

#[tokio::test]
async fn the_per_model_cap_holds_for_each_caller_of_a_custom_node() {
    let up = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    let node = "openai-compatible-capped";
    f.repo
        .create_provider_node(
            node,
            Some("openai-compatible"),
            Some("Capped"),
            &serde_json::from_value(json!({"prefix": "cap", "apiType": "chat", "baseUrl": up.url})).unwrap(),
        )
        .expect("node");
    f.upstream_conn(node, "conn-1", 1, &up.url);
    f.upstream_conn(node, "conn-2", 2, &up.url);
    f.upstream_conn("deepseek", "conn-ds", 1, &up.url);
    f.raw_settings(r#"{"perModelRateLimit":{"enabled":true,"limit":2,"windowMs":60000}}"#);
    let app = f.app();
    let ask = |model: &str, session: &str| {
        let mut request = chat(model);
        request["metadata"] = json!({"session_id": session});
        request
    };
    for want in [200, 200, 429] {
        let (status, headers, body) = call(&app, "/chat/completions", &ask("cap/m1", "s1")).await;
        assert_eq!(status.as_u16(), want, "{body}");
        if want == 429 {
            assert!(headers.contains_key("retry-after"), "{headers:?}");
            assert!(body.contains("per-model rate limit reached"), "{body}");
        }
    }
    assert_eq!(up.hits(), 2, "a refused turn reaches no account");
    for (model, session) in [("cap/m1", "s2"), ("cap/m2", "s1")] {
        let (status, _, body) = call(&app, "/chat/completions", &ask(model, session)).await;
        assert_eq!(status, StatusCode::OK, "{model} {session}: {body}");
    }
    for _ in 0..3 {
        let (status, _, _) = call(&app, "/chat/completions", &ask("deepseek/m1", "s1")).await;
        assert_eq!(status, StatusCode::OK, "the cap is for custom nodes only");
    }
}

// go: internal/handlers/chat/route_headers_test.go::TestRouteHeaders_ClearOnFailure
#[tokio::test]
async fn a_served_reply_names_its_route_and_a_failure_does_not() {
    let up = spawn_mock(|_, body| {
        if body["model"] == "bad" { Reply::json(400, r#"{"error":{"message":"no"}}"#) } else { Reply::ok("ok") }
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    f.combo("route-combo", &["deepseek/bad", "deepseek/good"], "fallback");
    let app = f.app();
    let names = ["x-9router-provider", "x-9router-model", "x-9router-combo", "x-9router-attempts"];
    let route = |headers: &axum::http::HeaderMap| {
        names.map(|name| headers.get(name).map(|value| value.to_str().unwrap().to_owned()))
    };
    let some = |value: &str| Some(value.to_owned());
    let (_, headers, _) = call(&app, "/chat/completions", &chat("deepseek/good")).await;
    assert_eq!(route(&headers), [some("deepseek"), some("good"), None, some("1")]);
    let (status, headers, body) = call(&app, "/chat/completions", &chat("route-combo")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(route(&headers), [some("deepseek"), some("good"), some("route-combo"), some("2")]);
    let (status, headers, _) = call(&app, "/chat/completions", &chat("deepseek/bad")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(route(&headers), [None, None, None, None]);
}
