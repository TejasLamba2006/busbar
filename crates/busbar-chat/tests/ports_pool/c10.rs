//! Batch of ported Go tests.

use std::time::Duration;

use axum::Extension;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use crate::common::{Reply, call, fixture, spawn_mock};
use busbar_auth::AuthenticatedApiKey;
use busbar_db::repo::CreateApiKeyParams;
use busbar_policy::semanticcache::{CacheControl, Config, LookupCtx};
use serde_json::{Value, json};
use tower::ServiceExt;

struct HoldGuard(i64);

impl Drop for HoldGuard {
    fn drop(&mut self) {
        busbar_policy::budget::settle(self.0);
    }
}

fn key_app(f: &crate::common::Fixture, raw_key: &str) -> axum::Router {
    let key = f.repo.get_api_key_by_key(raw_key).expect("key lookup").expect("key exists");
    f.app().layer(Extension(AuthenticatedApiKey(key)))
}

fn create_key(f: &crate::common::Fixture, id: &str, raw_key: &str) {
    f.repo.create_api_key(CreateApiKeyParams {
        id: id.into(),
        key: raw_key.into(),
        name: Some(id.into()),
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    }).expect("create API key");
}

async fn call_key(app: &axum::Router, session: &str, body: Value) -> (StatusCode, axum::http::HeaderMap, String) {
    let response = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/chat/completions")
            .header("content-type", "application/json")
            .header("x-session-id", session)
            .body(Body::from(body.to_string()))
            .expect("request"),
    ).await.expect("request route");
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await.expect("response body");
    (parts.status, parts.headers, String::from_utf8_lossy(&bytes).into_owned())
}

async fn assert_cache_is_per_key(settings: &str, tag: &str) {
    let upstream = spawn_mock(|_, _| Reply::ok("answer")).await;
    let f = fixture();
    f.upstream_conn("openai", tag, 0, &upstream.url);
    f.raw_settings(settings);
    create_key(&f, "iso-a", "sk-iso-cache-a");
    create_key(&f, "iso-b", "sk-iso-cache-b");
    let (a, b) = (key_app(&f, "sk-iso-cache-a"), key_app(&f, "sk-iso-cache-b"));
    let request = json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":tag}],"stream":false});
    for (app, hits, cached) in [(&a, 1, false), (&a, 1, true), (&b, 2, false), (&b, 2, true)] {
        let (status, headers, body) = call_key(app, "", request.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers.contains_key("x-cache"), cached, "{tag} after {hits} upstream calls");
        assert_eq!(upstream.hits(), hits, "{tag}");
    }
}

#[tokio::test]
async fn iso_response_caches_are_per_key() {
    assert_cache_is_per_key(r#"{"promptCacheEnabled":true}"#, "iso-prompt-cache").await;
    assert_cache_is_per_key(r#"{"semanticCacheEnabled":true}"#, "iso-semantic-cache").await;
}

// go: internal/handlers/chat/semantic_cache_test.go::TestChatHandler_SemanticCacheHit
#[tokio::test]
async fn semantic_cache_hit_serves_cached_answer_with_similarity() {
    let upstream = spawn_mock(|_, _| Reply::ok("uncached")).await;
    let f = fixture();
    f.upstream_conn("openai", "pool-c10-semantic-hit", 0, &upstream.url);
    f.raw_settings(r#"{"semanticCacheEnabled":true}"#);
    // The request path syncs this gate from the settings row; the entry below is stored first.
    f.state.semantic_cache_enabled.store(true, std::sync::atomic::Ordering::Relaxed);
    let request = json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"Ping 123"}],"stream":false});
    let context = LookupCtx {
        cache_control: CacheControl::default(),
        session_id: String::new(),
        steer: Vec::new(),
    };
    let cached = br#"{"id":"chatcmpl-cached","choices":[{"message":{"role":"assistant","content":"Pong 123"}}]}"#;
    f.state.semantic_cache.store(&context, &request, cached, "application/json").expect("store cache entry");

    let (status, headers, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers.get("x-cache").and_then(|value| value.to_str().ok()), Some("HIT"));
    assert!(headers.get("x-semantic-similarity").is_some_and(|value| !value.is_empty()));
    assert_eq!(body, std::str::from_utf8(cached).expect("cached JSON"));
    assert_eq!(upstream.hits(), 0);
}

// go: internal/handlers/chat/semantic_cache_test.go::TestChatHandler_SemanticCacheDisabledByDefault
#[tokio::test]
async fn semantic_cache_disabled_by_default_does_not_serve_cached_answer() {
    let f = fixture();
    let request = json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"Ping 123"}],"stream":false});
    let context = LookupCtx::default();
    f.state.semantic_cache.store(&context, &request, br#"{"cached":true}"#, "application/json").expect("store cache entry");

    let (status, headers, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_ne!(headers.get("x-cache").and_then(|value| value.to_str().ok()), Some("HIT"), "disabled cache served a response: {body}");
    assert_ne!(status, StatusCode::OK, "no upstream is configured: {body}");
}

// go: internal/handlers/chat/semantic_cache_test.go::TestChatHandler_CaptureWriterStoresCache
#[test]
fn semantic_cache_stores_captured_response_and_returns_exact_hit() {
    let cache = busbar_policy::semanticcache::Cache::new(Config {
        enabled: true,
        similarity_threshold: 0.95,
        ttl: Duration::from_secs(3600),
        max_entries: 100,
    }, None, None);
    let request = json!({"model":"gpt-4o","messages":[{"role":"user","content":"Store me"}]});
    let context = LookupCtx::default();
    let response = br#"{"result":"ok"}"#;
    cache.store(&context, &request, response, "application/json").expect("store captured response");
    let (entry, score) = cache.lookup(&context, &request).expect("cache hit");
    assert_eq!(score, 1.0);
    assert_eq!(entry.response_body, response);
}

// go: internal/handlers/chat/session_budget_test.go::TestSessionGateRefusesAtSpendCap
#[tokio::test]
async fn session_spend_gate_counts_settled_and_held_cost_then_releases_hold() {
    let upstream = spawn_mock(|_, _| Reply::ok("served")).await;
    let f = fixture();
    f.upstream_conn("openai", "pool-c10-session-cap", 0, &upstream.url);
    create_key(&f, "pool-c10-session-cap-key", "sk-pool-c10-session-cap");
    f.repo.set_api_key_session_caps("pool-c10-session-cap-key", 1_000_000, 0, false).expect("set spend cap");
    let session = "pool-c10-session-cap-session";
    busbar_policy::budget::session::charge_session("sk-pool-c10-session-cap", session, 600_000);
    let dimension = busbar_policy::budget::session::session_dim("sk-pool-c10-session-cap", session);
    let hold = busbar_policy::budget::reserve(&[dimension], 500_000);
    assert_ne!(hold, 0, "hold was not registered");
    let hold_guard = HoldGuard(hold);
    let app = key_app(&f, "sk-pool-c10-session-cap");
    let request = json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"hello"}]});

    let (status, headers, body) = call_key(&app, session, request.clone()).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(headers.get("x-budget-limit").and_then(|value| value.to_str().ok()), Some("1.00"));
    assert_eq!(headers.get("x-budget-spent").and_then(|value| value.to_str().ok()), Some("0.60"));
    busbar_policy::budget::settle(hold_guard.0);
    let (status, _, body) = call_key(&app, session, request).await;
    assert_eq!(status, StatusCode::OK, "settled usage is below cap once hold is released: {body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/tag_budget_test.go::TestTagBudgetGateRefusesExhaustedTag
#[tokio::test]
async fn exhausted_tag_budget_refuses_with_spend_headers() {
    use busbar_chat::usage_log::mask_api_key;
    use busbar_db::usage::UsageHistoryWrite;

    let upstream = spawn_mock(|_, _| Reply::ok("must not serve")).await;
    let f = fixture();
    // Go routes `other-tag` only to a connection that carries it, so the control request needs one.
    f.insert_conn(
        "deepseek",
        "pool-c10-tag-budget",
        0,
        &json!({"apiKey": "sk-tag-budget", "baseUrl": upstream.url, "allowPrivateNetworking": true, "providerSpecificData": {"tags": ["other-tag"]}}).to_string(),
    );
    let raw = "sk-pool-c10-tag-budget-key";
    create_key(&f, "pool-c10-tag-budget-key-id", raw);
    f.repo.insert_usage_history(&UsageHistoryWrite {
        provider: "deepseek".into(), model: "deepseek-chat".into(), connection_id: "pool-c10-tag-budget".into(),
        api_key: "sk-upstream".into(), client_key: mask_api_key(raw), endpoint: "/chat/completions".into(),
        prompt_tokens: 10, completion_tokens: 5, cost: 2.0, status: "success".into(),
        tokens: "{}".into(), meta: "{}".into(), tags: "team-a".into(), ..UsageHistoryWrite::default()
    }).expect("seed spend ledger");
    f.raw_settings(r#"{"tagBudgets":{"team-a":{"limitMicros":1000000,"period":"monthly"}}}"#);
    let app = key_app(&f, raw);
    let mut request = json!({"model":"deepseek/deepseek-chat","metadata":{"tags":["team-a"]},"messages":[{"role":"user","content":"hello"}]});
    let (status, headers, body) = call_key(&app, "", request.clone()).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(headers.get("x-budget-limit").and_then(|value| value.to_str().ok()), Some("1.00"));
    assert_eq!(headers.get("x-budget-spent").and_then(|value| value.to_str().ok()), Some("2.00"));
    assert!(body.contains("team-a"), "tag name missing from refusal: {body}");
    assert_eq!(upstream.hits(), 0);

    request["metadata"]["tags"] = json!(["other-tag"]);
    let (status, _, body) = call_key(&app, "", request).await;
    assert_eq!(status, StatusCode::OK, "unbudgeted tag should be admitted: {body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/tag_budget_test.go::TestTagBudgetGateInertWithoutAMatch
#[tokio::test]
async fn tag_budget_gate_admits_unmatched_untagged_and_keyless_requests() {
    let upstream = spawn_mock(|_, _| Reply::ok("admitted")).await;
    let f = fixture();
    f.insert_conn(
        "deepseek",
        "pool-c10-tag-inert",
        0,
        &json!({"apiKey": "sk-tag-inert", "baseUrl": upstream.url, "allowPrivateNetworking": true, "providerSpecificData": {"tags": ["other-tag", "team-a"]}}).to_string(),
    );
    create_key(&f, "pool-c10-tag-inert-key", "sk-pool-c10-tag-inert");
    f.raw_settings(r#"{"tagBudgets":{"team-a":{"limitMicros":1000000,"period":"monthly"}}}"#);
    // The key's own team-a spend is over the ceiling, so only the missing match or key can admit.
    f.repo.insert_usage_history(&busbar_db::usage::UsageHistoryWrite {
        provider: "deepseek".into(), model: "deepseek-chat".into(), connection_id: "pool-c10-tag-inert".into(),
        api_key: "sk-upstream".into(), client_key: busbar_chat::usage_log::mask_api_key("sk-pool-c10-tag-inert"),
        endpoint: "/chat/completions".into(), prompt_tokens: 10, completion_tokens: 5, cost: 2.0,
        status: "success".into(), tokens: "{}".into(), meta: "{}".into(), tags: "team-a".into(),
        ..busbar_db::usage::UsageHistoryWrite::default()
    }).expect("seed spend ledger");

    let authenticated = key_app(&f, "sk-pool-c10-tag-inert");
    for (name, request) in [
        ("unconfigured_tag", json!({"model":"deepseek/deepseek-chat","metadata":{"tags":["other-tag"]},"messages":[{"role":"user","content":"hi"}]})),
        ("untagged_request", json!({"model":"deepseek/deepseek-chat","messages":[{"role":"user","content":"hi"}]})),
    ] {
        let (status, _, body) = call_key(&authenticated, "", request).await;
        assert_eq!(status, StatusCode::OK, "{name}: {body}");
    }
    let keyless = json!({"model":"deepseek/deepseek-chat","metadata":{"tags":["team-a"]},"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = call(&f.app(), "/chat/completions", &keyless).await;
    assert_eq!(status, StatusCode::OK, "keyless_caller: {body}");
    assert_eq!(upstream.hits(), 3);
}

fn session_request(model: &str, session: &str) -> Value {
    json!({"model":model,"messages":[{"role":"user","content":"hello"}],"metadata":{"session_id":session}})
}

fn session_owner(accounts: &[crate::common::Mock], session: &str) -> Option<usize> {
    let owners = accounts
        .iter()
        .enumerate()
        .filter(|(_, account)| {
            account
                .bodies
                .lock()
                .iter()
                .any(|body| body["metadata"]["session_id"] == session)
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    (owners.len() == 1).then_some(owners[0])
}

// go: internal/handlers/chat/session_affinity_e2e_test.go::TestSessionAffinity_MultiTerminalSimulation
#[tokio::test]
async fn multiple_terminals_keep_distinct_accounts_through_concurrent_turns() {
    let accounts = [
        spawn_mock(|_, _| Reply::ok("response")).await,
        spawn_mock(|_, _| Reply::ok("response")).await,
        spawn_mock(|_, _| Reply::ok("response")).await,
    ];
    let f = fixture();
    for (index, account) in accounts.iter().enumerate() {
        f.upstream_conn("openai", &format!("pool-c10-terminal-{index}"), index as i64, &account.url);
    }
    f.raw_settings(r#"{"providerStrategies":{"openai":{"rotateStrategy":"round-robin"}}}"#);
    let app = f.app();
    let sessions = ["pool-c10-terminal-a", "pool-c10-terminal-b", "pool-c10-terminal-c"];

    // Selected without a dial, as in Go: a measured latency would make the rotation prefer the faster account.
    let owners = sessions.map(|session| {
        let ctx = busbar_chat::connections::SelectCtx { session_id: session.into(), ..Default::default() };
        f.state.get_best_connection("openai", "", &[], "gpt-4o", &ctx).expect("account").conn.id
    });
    assert_eq!(
        owners,
        ["pool-c10-terminal-0", "pool-c10-terminal-1", "pool-c10-terminal-2"],
        "new terminals must distribute across accounts"
    );

    let app_ref = &app;
    let requests = [0, 1, 2].map(|index| {
        futures::future::join_all((0..5).map(move |_| async move {
            call(app_ref, "/chat/completions", &session_request("openai/gpt-4o", sessions[index])).await
        }))
    });
    let [a_request, b_request, c_request] = requests;
    let (a, b, c) = tokio::join!(a_request, b_request, c_request);
    for (session, replies) in sessions.into_iter().zip([a, b, c]) {
        for (status, _, body) in replies {
            assert_eq!(status, StatusCode::OK, "{session}: {body}");
        }
    }
    assert_eq!(sessions.map(|session| session_owner(&accounts, session)), [Some(0), Some(1), Some(2)]);

    for _ in 0..3 {
        let (status, _, body) = call(&app, "/chat/completions", &json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"unaffiliated"}]})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    // Terminal 1 is still pinned to its account after the interleaved non-session traffic.
    let (status, _, body) = call(&app, "/chat/completions", &session_request("openai/gpt-4o", sessions[0])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(sessions.map(|session| session_owner(&accounts, session)), [Some(0), Some(1), Some(2)], "non-session requests must not change terminal ownership");
}

// go: internal/handlers/chat/session_failover_test.go::TestHandleAccountFallback_MultiTurnSessionAffinity
#[tokio::test]
async fn multi_turn_sessions_remain_pinned_to_their_first_account() {
    let accounts = [
        spawn_mock(|_, _| Reply::ok("one")).await,
        spawn_mock(|_, _| Reply::ok("two")).await,
        spawn_mock(|_, _| Reply::ok("three")).await,
    ];
    let f = fixture();
    for (index, account) in accounts.iter().enumerate() {
        f.upstream_conn("deepseek", &format!("pool-c10-multiturn-{index}"), index as i64, &account.url);
    }
    f.raw_settings(r#"{"providerStrategies":{"deepseek":{"rotateStrategy":"round-robin"}}}"#);
    let app = f.app();
    for session in ["pool-c10-live-a", "pool-c10-live-b", "pool-c10-live-a", "pool-c10-live-b"] {
        let (status, _, body) = call(&app, "/chat/completions", &session_request("deepseek/deepseek-chat", session)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!([session_owner(&accounts, "pool-c10-live-a"), session_owner(&accounts, "pool-c10-live-b")], [Some(0), Some(1)]);
    assert_eq!(accounts.map(|account| account.hits()), [2, 2, 0]);
}

// go: internal/handlers/chat/session_rotation_test.go::TestGetBestConnection_RandomStrategyDoesNotPinAffinity
#[tokio::test]
async fn random_strategy_does_not_pin_a_session_to_one_account() {
    let accounts = [
        spawn_mock(|_, _| Reply::ok("one")).await,
        spawn_mock(|_, _| Reply::ok("two")).await,
        spawn_mock(|_, _| Reply::ok("three")).await,
    ];
    let f = fixture();
    for (index, account) in accounts.iter().enumerate() {
        f.upstream_conn("openai", &format!("pool-c10-random-{index}"), index as i64, &account.url);
    }
    f.raw_settings(r#"{"providerStrategies":{"openai":{"rotateStrategy":"random"}}}"#);
    let app = f.app();
    for _ in 0..30 {
        let (status, _, body) = call(&app, "/chat/completions", &session_request("openai/gpt-4o", "pool-c10-random-session")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert!(accounts.iter().filter(|account| account.hits() > 0).count() > 1, "random rotation pinned the session: {:?}", accounts.map(|account| account.hits()));
}

// go: internal/handlers/chat/rtk_metrics_test.go::TestTryForwardWithConnection_RTKEndToEnd
#[tokio::test]
async fn rtk_compresses_tool_output_on_the_served_request_and_persists_metrics() {
    use busbar_db::SqlExt;
    use std::io::Write;
    use std::sync::Arc;

    #[derive(Clone, Default)]
    struct Logs(Arc<parking_lot::Mutex<Vec<u8>>>);
    impl Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
        type Writer = Logs;
        fn make_writer(&'a self) -> Logs { self.clone() }
    }

    let logs = Logs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let upstream = spawn_mock(|_, _| Reply::ok("done")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c10-rtk-e2e", 0, &upstream.url);
    f.raw_settings(r#"{"rtkEnabled":true,"rtkDeduplicate":true,"rtkMaxLines":250,"rtkMaxChars":10485760,"observabilityMode":"full"}"#);
    let original = "repetitive tool log line\n".repeat(300);
    let original_len = original.len();
    let request = json!({"model":"deepseek/deepseek-chat","messages":[{"role":"tool","content":original}]});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(upstream.bodies.lock()[0]["messages"][0]["content"].as_str().is_some_and(|sent| sent.len() < original_len), "the served request reached upstream without RTK compression");
    assert!(f.state.usage_writer.flush(Duration::from_secs(5)), "usage write did not flush");
    let output = String::from_utf8_lossy(&logs.0.lock()).into_owned();
    for expected in ["RTK compressed tool output", "orig_est=", "compressed_est=", "saved_est=", "saved_pct=", "compressed="] {
        assert!(output.contains(expected), "{expected} missing from RTK/usage logs: {output}");
    }
    let stored = f.db.with(|conn| conn.query_row(
        "SELECT CAST(data AS TEXT) FROM requestDetails WHERE connectionId = ? ORDER BY rowid DESC LIMIT 1",
        ["pool-c10-rtk-e2e"],
        |row| row.get::<_, String>(0),
    ).db()).expect("request detail");
    let detail: Value = serde_json::from_str(&stored).expect("request detail JSON");
    for field in ["original_input_tokens", "saved_tokens", "saved_percent"] {
        assert!(detail["tokens"][field].as_i64().is_some_and(|value| value > 0), "{field} missing from stored metrics: {detail}");
    }
}


// go: internal/handlers/chat/stream_peek_deadline_test.go::TestHandleStreamResponse_PeekDeadlineFailsOverToNextAccount
#[tokio::test]
async fn first_event_timeout_fails_over_to_another_account() {
    use axum::{Router, body::Body, http::{Request, StatusCode, header}};
    use bytes::Bytes;

    let slow = Router::new().fallback(|request: Request<Body>| async move {
        let _ = axum::body::to_bytes(request.into_body(), 1 << 20).await;
        let stream = async_stream::stream! {
            tokio::time::sleep(Duration::from_millis(60)).await;
            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(b"data: {\"choices\":[{\"delta\":{\"content\":\"too late\"}}]}\n\n"));
            yield Ok(Bytes::from_static(b"data: [DONE]\n\n"));
        };
        axum::response::Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(stream))
            .expect("delayed SSE body")
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind delayed upstream");
    let slow_url = format!("http://{}", listener.local_addr().expect("delayed upstream address"));
    tokio::spawn(async move { axum::serve(listener, slow).await.expect("delayed upstream") });
    let healthy = spawn_mock(|_, _| Reply::json(
        200,
        "data: {\"choices\":[{\"delta\":{\"content\":\"healthy\"}}]}\n\ndata: [DONE]\n\n",
    ).header("content-type", "text/event-stream")).await;

    let f = fixture();
    let node = "openai-compatible-c10-first-event-timeout";
    f.repo.create_provider_node(
        node,
        Some("openai-compatible"),
        Some(node),
        json!({"prefix":"c10firsttimeout","apiType":"openai-compatible","baseUrl":slow_url}).as_object().expect("node data"),
    ).expect("create provider node");
    f.repo.set_provider_limits(
        node,
        &busbar_db::repo::ProviderLimits { upstream_timeout_ms: 25, ..Default::default() },
    ).expect("set first-event bound");
    f.upstream_conn(node, "pool-c10-first-event-slow", 0, &slow_url);
    f.upstream_conn(node, "pool-c10-first-event-healthy", 1, &healthy.url);

    let request = json!({"model":"c10firsttimeout/fake-model","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = tokio::time::timeout(
        Duration::from_secs(2),
        call(&f.app(), "/chat/completions", &request),
    ).await.expect("fallback stalled beyond bounded response");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("healthy"), "the first account's late answer was not failed over: {body}");
    assert_eq!(healthy.hits(), 1, "the next account did not serve after the first-event deadline");
}


/// An SSE upstream that answers 200 with its headers and then never sends an event.
async fn spawn_silent_sse() -> String {
    use axum::{Router, body::Body, http::header};
    let silent = Router::new().fallback(|| async {
        axum::response::Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(futures::stream::pending::<Result<bytes::Bytes, std::io::Error>>()))
            .expect("silent SSE body")
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind silent upstream");
    let url = format!("http://{}", listener.local_addr().expect("silent upstream address"));
    tokio::spawn(async move { axum::serve(listener, silent).await.expect("silent upstream") });
    url
}

// go: internal/handlers/chat/stream_peek_deadline_test.go::TestHandleStreamResponse_PeekDeadlineContract
#[tokio::test]
async fn a_request_deadline_or_hangup_during_the_peek_does_not_rotate_accounts() {
    let silent = spawn_silent_sse().await;
    let healthy = spawn_mock(|_, _| Reply::json(
        200,
        "data: {\"choices\":[{\"delta\":{\"content\":\"healthy\"}}]}\n\ndata: [DONE]\n\n",
    ).header("content-type", "text/event-stream")).await;
    let f = fixture();
    f.upstream_conn("openai", "pool-c10-peek-silent", 0, &silent);
    f.upstream_conn("openai", "pool-c10-peek-healthy", 1, &healthy.url);
    let request = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]});

    // The gateway's own deadline answers 504 and the account was never exercised.
    f.raw_settings(r#"{"totalRequestTimeoutMs":300}"#);
    let (status, _, body) = tokio::time::timeout(Duration::from_secs(5), call(&f.app(), "/chat/completions", &request))
        .await
        .expect("the request deadline never cut the silent stream");
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    assert!(body.contains("total request timeout"), "{body}");
    assert_eq!(healthy.hits(), 0, "a request deadline must not rotate to the next account");

    // A client hangup ends the turn the same way: the abandoned request never reaches account two.
    f.raw_settings(r#"{"totalRequestTimeoutMs":0}"#);
    let app = f.app();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), call(&app, "/chat/completions", &request)).await.is_err(),
        "the silent stream answered before the hangup"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(healthy.hits(), 0, "a hung-up client must not rotate to the next account");
}

// go: internal/handlers/chat/stalled_tool_loop_intervention_test.go::TestCheckStalledToolLoop
#[tokio::test]
async fn stalled_tool_loop_guard_logs_and_leaves_turn_unhandled() {
    use std::io::Write;
    use std::sync::Arc;

    #[derive(Clone, Default)]
    struct Logs(Arc<parking_lot::Mutex<Vec<u8>>>);
    impl Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
        type Writer = Logs;
        fn make_writer(&'a self) -> Logs { self.clone() }
    }

    let logs = Logs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let openai = spawn_mock(|_, _| Reply::ok("openai allowed")).await;
    let claude = spawn_mock(|_, _| Reply::json(
        200,
        r#"{"id":"msg-1","type":"message","role":"assistant","content":[{"type":"text","text":"claude allowed"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
    )).await;
    let f = fixture();
    f.upstream_conn("openai", "pool-c10-stalled-openai", 0, &openai.url);
    f.upstream_conn("anthropic", "pool-c10-stalled-claude", 0, &claude.url);

    let openai_loop = json!([
        {"role":"assistant","tool_calls":[{"id":"call-1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"pwd\"}"}}]},
        {"role":"tool","content":"/app"},
        {"role":"assistant","tool_calls":[{"id":"call-2","type":"function","function":{"name":"bash","arguments":"{\"command\":\"pwd\"}"}}]},
        {"role":"tool","content":"/app"},
        {"role":"assistant","tool_calls":[{"id":"call-3","type":"function","function":{"name":"bash","arguments":"{\"command\":\"pwd\"}"}}]}
    ]);
    let (status, _, body) = call(&f.app(), "/chat/completions", &json!({"model":"openai/gpt-4o","messages":openai_loop})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("openai allowed"), "loop must pass through: {body}");

    let non_loop = json!([
        {"role":"assistant","tool_calls":[{"type":"function","function":{"name":"bash","arguments":"{\"command\":\"pwd\"}"}}]},
        {"role":"tool","content":"/app"},
        {"role":"assistant","tool_calls":[{"type":"function","function":{"name":"bash","arguments":"{\"command\":\"ls\"}"}}]}
    ]);
    let (status, _, body) = call(&f.app(), "/chat/completions", &json!({"model":"openai/gpt-4o","messages":non_loop})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("openai allowed"), "non-loop must pass through: {body}");

    let claude_loop = json!([
        {"role":"assistant","content":[{"type":"tool_use","id":"tool-1","name":"read_file","input":{"path":"a.go"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"tool-1","content":"not found"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"tool-2","name":"read_file","input":{"path":"a.go"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"tool-2","content":"not found"}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"tool-3","name":"read_file","input":{"path":"a.go"}}]}
    ]);
    let (status, _, body) = call(&f.app(), "/messages", &json!({"model":"anthropic/claude-3-7-sonnet","max_tokens":128,"messages":claude_loop})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("claude allowed"), "Claude loop must pass through: {body}");

    let warnings = String::from_utf8_lossy(&logs.0.lock()).into_owned();
    // The guard logs the model the client named, prefix included (Go `reqBody.Model`).
    assert!(warnings.contains("tool=bash count=3 model=openai/gpt-4o"), "OpenAI loop warning missing: {warnings}");
    assert!(warnings.contains("tool=read_file count=3 model=anthropic/claude-3-7-sonnet"), "Claude loop warning missing: {warnings}");
    assert_eq!(warnings.matches("stalled tool loop detected").count(), 2, "the non-loop must not warn: {warnings}");
}

// go: internal/handlers/chat/stream_peek_forward_test.go::TestHandleStreamResponse_RefusesEmptyTurnBeforeCommit
#[tokio::test]
async fn empty_stream_turns_are_refused_without_committing_sse() {

    for (index, payload) in [
        "",
        ": keep-alive\n\n: keep-alive\n\n",
        "data: [DONE]\n\n",
    ].into_iter().enumerate() {
        let upstream = spawn_mock(move |_, _| {
            Reply::json(200, payload).header("content-type", "text/event-stream")
        }).await;
        let f = fixture();
        f.upstream_conn("openai", &format!("pool-c10-empty-stream-{index}"), 0, &upstream.url);
        let request = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]});
        let (status, headers, body) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
        assert_ne!(headers.get("content-type").and_then(|value| value.to_str().ok()), Some("text/event-stream"));
        assert!(!body.contains("keep-alive") && !body.contains("[DONE]"), "empty upstream bytes were committed: {body}");
        assert_eq!(upstream.hits(), 1);
    }
}

// go: internal/handlers/chat/stream_peek_forward_test.go::TestHandleStreamResponse_ReplaysPeekedPayloads
#[tokio::test]
async fn stream_peek_replays_every_payload_in_order() {
    let payloads = [
        r#"{"choices":[{"delta":{"role":"assistant"}}]}"#,
        r#"{"choices":[{"delta":{"content":"hi"}}]}"#,
        "[DONE]",
    ];
    let stream = format!(
        ": keep-alive\r\ndata: {}\r\n\r\ndata: {}\r\n\r\ndata: {}\r\n\r\n",
        payloads[0], payloads[1], payloads[2]
    );
    let upstream = spawn_mock(move |_, _| Reply::json(200, &stream).header("content-type", "text/event-stream")).await;
    let f = fixture();
    f.upstream_conn("openai", "pool-c10-stream-replay", 0, &upstream.url);
    let request = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Go re-frames every event as `data: <payload>\n\n`; the Rust relay keeps the upstream's own
    // framing (comment lines, CRLF) and, like Go's `SSECopy`, closes a `[DONE]` that no
    // finish_reason preceded with one `stop` frame. The payloads themselves must arrive once, in order.
    const SYNTHESIZED_STOP: &str = r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#;
    let received: Vec<&str> = body
        .lines()
        .filter_map(|line| line.trim().strip_prefix("data:"))
        .map(str::trim)
        .filter(|payload| *payload != SYNTHESIZED_STOP)
        .collect();
    assert_eq!(received, payloads, "peeked stream payloads changed, disappeared, duplicated, or reordered: {body:?}");
}

// go: internal/handlers/chat/stream_peek_forward_test.go::TestHandleStreamResponse_RefusesErrorEventBeforeCommit
#[tokio::test]
async fn stream_error_event_keeps_provider_status_before_sse_commit() {
    let upstream = spawn_mock(|_, _| Reply::json(
        200,
        "event: error\ndata: {\"error\":{\"code\":429,\"message\":\"model overloaded\"}}\n\n",
    ).header("content-type", "text/event-stream")).await;
    let f = fixture();
    f.upstream_conn("openai", "pool-c10-stream-error", 0, &upstream.url);
    let request = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, headers, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(body.contains("model overloaded"), "provider's error message was lost: {body}");
    assert_ne!(headers.get("content-type").and_then(|value| value.to_str().ok()), Some("text/event-stream"));
}

// go: internal/handlers/chat/stream_peek_forward_test.go::TestHandleStreamResponse_ServesOpaquePayloads
#[tokio::test]
async fn opaque_provider_sse_payloads_are_forwarded() {
    let upstream = spawn_mock(|_, _| Reply::json(
        200,
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hi\"}}\n\n",
    ).header("content-type", "text/event-stream")).await;
    let f = fixture();
    f.upstream_conn("openai", "pool-c10-opaque-stream", 0, &upstream.url);
    let request = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("content_block_delta") && body.contains("\"text\":\"hi\""), "opaque stream content was not forwarded: {body}");
}

