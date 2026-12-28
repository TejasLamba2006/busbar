//! Codex account order and service tier through the real chat route.

mod common;

use axum::http::StatusCode;
use base64::Engine;
use common::{Fixture, Mock, Reply, call, chat, fixture, spawn_mock};
use serde_json::{Value, json};

const MODEL: &str = "codex/gpt-6-astra";

fn token(plan: &str, account: &str) -> String {
    let claims = json!({"https://api.openai.com/auth":
        {"chatgpt_plan_type": plan, "chatgpt_account_id": account}});
    let payload =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
    format!("header.{payload}.sig")
}

async fn codex_upstream() -> Mock {
    spawn_mock(|_, _| {
        let events = [
            json!({"type": "response.created", "response": {"id": "r1"}}),
            json!({"type": "response.output_text.delta", "delta": "ok"}),
            json!({"type": "response.completed", "response": {"id": "r1", "status": "completed",
                "output": [{"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": "ok"}]}],
                "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}),
        ];
        let body = events
            .iter()
            .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
            .collect::<String>();
        Reply { headers: vec![("content-type".into(), "text/event-stream".into())], ..Reply::json(200, &body) }
    })
    .await
}

fn account(f: &Fixture, provider: &str, id: &str, priority: i64, url: &str, token: &str, psd: Value) {
    let data = json!({"apiKey": token, "baseUrl": url, "allowPrivateNetworking": true,
        "providerSpecificData": psd});
    f.insert_conn(provider, id, priority, &data.to_string());
}

/// The third token belongs to another workspace, so its plan never counts.
fn roster(f: &Fixture, provider: &str, url: &str) -> [(&'static str, String); 3] {
    let seats = [
        ("conn-free", token("free", "acct-mine")),
        ("conn-plus", token("plus", "acct-mine")),
        ("conn-pro", token("pro", "acct-other")),
    ];
    for (priority, (id, token)) in seats.iter().enumerate() {
        account(f, provider, id, priority as i64 + 1, url, token, json!({"chatgptAccountId": "acct-mine"}));
    }
    seats
}

fn dialled(upstream: &Mock, seats: &[(&'static str, String)]) -> Vec<&'static str> {
    let headers = upstream.headers.lock();
    headers
        .iter()
        .filter_map(|headers| {
            let sent = headers.get("authorization")?.strip_prefix("Bearer ")?;
            seats.iter().find(|(_, token)| token == sent).map(|(id, _)| *id)
        })
        .collect()
}

fn plan_order(f: &Fixture, enabled: bool, tiers: &[&str], strategy: &str) {
    f.raw_settings(
        &json!({"codexPlanOrderEnabled": enabled, "codexPlanOrderTiers": tiers,
            "providerStrategies": {"codex": {"rotateStrategy": strategy}}})
        .to_string(),
    );
}

// go: internal/handlers/chat/codex_plan_order_test.go::TestCodexPlanOrderDirectAndFailover
#[tokio::test]
async fn the_plan_list_decides_which_codex_account_is_dialled_first() {
    for (enabled, tiers, strategy, want) in [
        (true, &["plus", "free"][..], "", "conn-plus"),
        (true, &["plus"], "", "conn-plus"),
        (true, &["free"], "", "conn-free"),
        (true, &["pro", "plus"], "", "conn-plus"),
        (false, &["pro", "plus", "free"], "", "conn-free"),
        (true, &[], "", "conn-free"),
        (true, &["plus", "free"], "round-robin", "conn-plus"),
        (true, &["plus", "free"], "random", "conn-plus"),
        (false, &["plus", "free"], "round-robin", "conn-free"),
    ] {
        let upstream = codex_upstream().await;
        let f = fixture();
        let seats = roster(&f, "codex", &upstream.url);
        plan_order(&f, enabled, tiers, strategy);
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat(MODEL)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(dialled(&upstream, &seats), [want], "{enabled} {tiers:?} {strategy}");
    }
}

// go: internal/handlers/chat/codex_plan_order_test.go::TestCodexPlanOrderRanksWholeList
// go: internal/handlers/chat/codex_plan_order_test.go::TestCodexPlanOrderStoredPriorityNotRewritten
#[tokio::test]
async fn failover_follows_the_plan_order_and_keeps_the_stored_priority() {
    let upstream = spawn_mock(|_, _| Reply::json(429, r#"{"error":{"message":"slow down"}}"#)).await;
    let f = fixture();
    let seats = roster(&f, "codex", &upstream.url);
    plan_order(&f, true, &["plus", "free"], "");
    call(&f.app(), "/chat/completions", &chat(MODEL)).await;
    assert_eq!(dialled(&upstream, &seats), ["conn-plus", "conn-free", "conn-pro"]);
    for (id, priority) in [("conn-free", 1), ("conn-plus", 2), ("conn-pro", 3)] {
        let row = f.repo.get_provider_connection_by_id(id).unwrap().unwrap();
        assert_eq!(row.priority, Some(priority), "{id}");
    }
}

// go: internal/handlers/chat/codex_plan_order_test.go::TestCodexPlanOrderOtherProviderUnchanged
#[tokio::test]
async fn the_plan_list_leaves_other_providers_alone() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    let seats = roster(&f, "deepseek", &upstream.url);
    plan_order(&f, true, &["plus", "free"], "");
    call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(dialled(&upstream, &seats), ["conn-free"]);
}

// go: internal/handlers/chat/codex_plan_order_test.go::TestCodexPlanOrderSessionAffinityWinsOverTier
#[tokio::test]
async fn a_bound_conversation_beats_the_plan_order() {
    let upstream = codex_upstream().await;
    let f = fixture();
    let seats = roster(&f, "codex", &upstream.url);
    plan_order(&f, true, &["plus", "free"], "round-robin");
    f.state.session_affinity.bind("codex", "gpt-6-astra", "s1", "conn-free", false);
    let mut request = chat(MODEL);
    request["metadata"] = json!({"session_id": "s1"});
    call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(dialled(&upstream, &seats), ["conn-free"]);
}

// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_TryForwardWithConnectionIntegration
#[tokio::test]
async fn the_account_fast_switch_reaches_the_wire_for_every_client() {
    let chat_body = json!({"model": MODEL, "messages": [{"role": "user", "content": "hi"}]});
    let messages_body = json!({"model": MODEL, "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]});
    let responses_body = json!({"model": MODEL, "input": "hi"});
    for (path, body) in [
        ("/chat/completions", chat_body),
        ("/messages", messages_body),
        ("/responses", responses_body),
    ] {
        for (switch, want) in [(true, Some("priority")), (false, None)] {
            let upstream = codex_upstream().await;
            let f = fixture();
            account(&f, "codex", "conn-fast", 1, &upstream.url, "sk-fast", json!({"codexFastMode": switch}));
            let (status, _, reply) = call(&f.app(), path, &body).await;
            assert_eq!(status, StatusCode::OK, "{path} {reply}");
            let sent = upstream.bodies.lock();
            assert_eq!(sent[0].get("service_tier").and_then(Value::as_str), want, "{path} {}", sent[0]);
        }
    }
}

#[tokio::test]
async fn a_fast_suffix_on_the_model_reaches_the_wire() {
    for (model, want_model, want_tier) in [
        ("codex/gpt-6-astra(fast)", "gpt-6-astra", Some("priority")),
        ("codex/gpt-6-astra(high,fast)", "gpt-6-astra", Some("priority")),
        ("codex/gpt-6-astra(standard)", "gpt-6-astra", None),
    ] {
        let upstream = codex_upstream().await;
        let f = fixture();
        account(&f, "codex", "conn-fast", 1, &upstream.url, "sk-fast", json!({"codexFastMode": true}));
        let (status, _, reply) = call(&f.app(), "/chat/completions", &chat(model)).await;
        assert_eq!(status, StatusCode::OK, "{model} {reply}");
        let sent = upstream.bodies.lock();
        assert_eq!(sent[0]["model"], want_model);
        assert_eq!(sent[0].get("service_tier").and_then(Value::as_str), want_tier, "{model}");
    }
}

/// Codex runs a persistent turn itself and tells the backend `disabled`.
#[tokio::test]
async fn persistent_effort_reaches_the_wire_for_the_model_that_has_it() {
    let user = json!([{"role": "user", "content": "hi"}]);
    for (path, body, want) in [
        ("/chat/completions", json!({"model": "codex/gpt-6.3-astra(persistent)", "messages": user}), Some("disabled")),
        ("/chat/completions", json!({"model": "codex/gpt-6.3-astra[1m]", "messages": user, "reasoning_effort": "persistent"}), Some("disabled")),
        ("/responses", json!({"model": "codex/gpt-6.3-astra", "input": "hi", "reasoning": {"effort": "persistent"}}), Some("disabled")),
        ("/responses", json!({"model": "codex/gpt-6.3-astra(persistent)", "input": "hi"}), Some("disabled")),
        ("/messages", json!({"model": "codex/gpt-6.3-astra(persistent)", "max_tokens": 64, "messages": user}), Some("disabled")),
        ("/chat/completions", json!({"model": "codex/gpt-6.3-astra(max)", "messages": user}), Some("max")),
        // Other models have no such effort: the suffix is dropped and the request's own effort counts.
        ("/chat/completions", json!({"model": "codex/gpt-6.2-sol(persistent)", "messages": user, "reasoning_effort": "high"}), Some("high")),
        ("/responses", json!({"model": "codex/gpt-6.2-sol(persistent)", "input": "hi", "reasoning": {"effort": "low"}}), Some("low")),
    ] {
        let upstream = codex_upstream().await;
        let f = fixture();
        account(&f, "codex", "conn-a", 1, &upstream.url, "sk-a", json!({}));
        let (status, _, reply) = call(&f.app(), path, &body).await;
        assert_eq!(status, StatusCode::OK, "{body} {reply}");
        let sent = upstream.bodies.lock();
        assert_eq!(sent[0].pointer("/reasoning/effort").and_then(Value::as_str), want, "{path} {body} sent {}", sent[0]);
        assert!(!sent[0]["model"].as_str().unwrap().contains('('), "{body}");
    }
}
