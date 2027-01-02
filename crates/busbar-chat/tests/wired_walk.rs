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
async fn dropped_dial_clears_pending_request() {
    let up = spawn_mock(|_, _| Reply::ok("late").after(std::time::Duration::from_secs(30))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    let app = f.app();
    // The client goes away before the upstream answers.
    let request = chat("deepseek/deepseek-chat");
    let gone = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        call(&app, "/chat/completions", &request),
    )
    .await;
    assert!(gone.is_err());
    assert_eq!(up.hits(), 1, "the dial had started");
    assert!(f.state.tracker.active_state(None).active_requests.is_empty());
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

#[tokio::test]
async fn a_cooling_down_refusal_says_why_until_a_success_clears_it() {
    const KEY: &str = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
    let up = spawn_mock(|hit, _| {
        if hit == 1 {
            let message = format!("You have no credits remaining. Key {KEY}");
            Reply::json(402, &json!({"error": {"message": message}}).to_string())
        } else {
            Reply::ok("ok")
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    let app = f.app();
    let ask = chat("deepseek/deepseek-chat");
    let (status, _, body) = call(&app, "/chat/completions", &ask).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");

    let says_why = |body: &str| {
        assert!(body.contains("[402]: You have no credits remaining"), "{body}");
        assert!(body.contains("(reset after "), "{body}");
        assert!(!body.contains(KEY), "{body}");
    };
    let (status, _, body) = call(&app, "/chat/completions", &ask).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body.contains("[deepseek/deepseek-chat] [402]"), "{body}");
    says_why(&body);
    // Only the account cooldown left: the selector refuses instead, with the same reason.
    f.exec(r#"UPDATE providerConnections SET data = json_remove(data, '$."modelLock_deepseek-chat"')"#, vec![]);
    let (_, _, body) = call(&app, "/chat/completions", &ask).await;
    assert!(body.contains("all in cooldown"), "{body}");
    says_why(&body);
    assert_eq!(up.hits(), 1, "a refused turn reaches no account");

    f.exec("UPDATE providerConnections SET data = json_remove(data, '$.rateLimitedUntil')", vec![]);
    let (status, _, body) = call(&app, "/chat/completions", &ask).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(f.state.usage_writer.flush(std::time::Duration::from_secs(5)));
    f.repo.lock_connection_model("conn-1", "deepseek-chat", 600, 0).expect("lock");
    let (_, _, body) = call(&app, "/chat/completions", &ask).await;
    assert!(body.contains("provider deepseek/deepseek-chat is unhealthy"), "{body}");
}

#[tokio::test]
async fn a_codex_account_without_the_model_is_locked_alone() {
    let up = spawn_mock(|hit, _| {
        if hit == 1 {
            let message = "The 'gpt-5.5' model is not supported when using Codex with a ChatGPT account.";
            Reply::json(400, &json!({"error": {"message": message, "code": "model_not_found"}}).to_string())
        } else {
            Reply::json(200, "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{}}\n\n")
                .header("content-type", "text/event-stream")
        }
    })
    .await;
    let f = fixture();
    for (id, priority) in [("free", 1), ("team", 2)] {
        let data = json!({"accessToken": format!("tok-{id}"), "baseUrl": up.url, "allowPrivateNetworking": true});
        f.insert_conn("codex", id, priority, &data.to_string());
    }
    let app = f.app();
    let mut ask = chat("codex/gpt-5.5");
    ask["stream"] = json!(true);
    for _ in 0..2 {
        let (status, _, body) = call(&app, "/chat/completions", &ask).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let sent: Vec<String> = up.headers.lock().iter().filter_map(|h| h.get("authorization").cloned()).collect();
    assert_eq!(sent, ["Bearer tok-free", "Bearer tok-team", "Bearer tok-team"]);
    let free = f.repo.get_provider_connections("codex", true).expect("rows");
    let data: Value = serde_json::from_str(&free.iter().find(|c| c.id == "free").expect("free").data).expect("data");
    assert!(data["modelLock_gpt-5.5"].is_string(), "{data}");
    assert!(data["rateLimitedUntil"].is_null(), "{data}");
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
    let names = ["x-busbar-provider", "x-busbar-model", "x-busbar-combo", "x-busbar-attempts"];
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
