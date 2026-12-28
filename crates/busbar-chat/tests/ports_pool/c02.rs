//! Batch of ported Go tests.

use std::sync::Arc;

use axum::{Router, http::{HeaderMap, Uri}};
use busbar_chat::{combo::strategy::ComboState, live_catalog};
use busbar_providers::{caps::get_capabilities_detail_for_model, live_limits::register_live_provider_token_limits};
use busbar_tokensaver::TokenSaverConfig;
use serde_json::{Value, json};

use crate::common::{Reply, call, chat, fixture, spawn_mock};

fn obj(value: Value) -> busbar_db::repo::Obj {
    value.as_object().cloned().expect("JSON object")
}

// go: internal/handlers/chat/compatible_base_url_test.go::TestCompatibleNodeModelsURLFollowsTheChatRoute
#[test]
fn compatible_node_models_url_follows_chat_route() {
    for (name, base, want) in [
        ("vendor-prefixed versioned base", "https://anyrouter.dev/api/v1", "https://anyrouter.dev/api/v1/models"),
        ("trailing slash on a versioned base", "https://anyrouter.dev/api/v1/", "https://anyrouter.dev/api/v1/models"),
        ("bare host gains the v1 lane", "https://api.example.com", "https://api.example.com/v1/models"),
        ("v1 prefix is not doubled", "https://api.example.com/v1", "https://api.example.com/v1/models"),
        ("vendor segment before version", "https://api.example.com/openai/v1", "https://api.example.com/openai/v1/models"),
        ("full chat route is reduced to models", "https://api.example.com/v1/chat/completions", "https://api.example.com/v1/models"),
        ("named route keeps its models child", "https://api.example.com/v1/proxy", "https://api.example.com/v1/proxy/models"),
    ] {
        assert_eq!(live_catalog::compatible_node_models_url(base), want, "{name}");
    }
}

// go: internal/handlers/chat/compatible_base_url_test.go::TestFetchCompatibleNodeModelsRequestsVersionedModelsRoute
// go: internal/handlers/chat/compatible_base_url_test.go::TestFetchCompatibleNodeModelsKeepsDeclaredWindows
#[tokio::test]
async fn compatible_node_fetch_uses_versioned_route_and_keeps_limits() {
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let captured = seen.clone();
    let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let captured = captured.clone();
        async move {
            captured.lock().push((uri.path().to_owned(), headers.get("user-agent").and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned()));
            axum::Json(json!({"data":[
                {"id":"vendor/big","context_length":1000000,"top_provider":{"max_completion_tokens":131072}},
                {"id":"vendor/camel","contextLength":262144,"maxOutputTokens":32000},
                {"id":"vendor/limit","limit":{"context":512000,"output":64000}},
                {"id":"vendor/bare"}
            ]}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("mock server"); });
    let base = format!("http://{address}/api/v1");
    let f = fixture();
    f.state.live_catalog.invalidate("");
    let override_base = format!("{base}/override");
    let expected_paths = ["/api/v1/models".to_owned(), "/api/v1/override/models".to_owned()];
    let cases = [
        ("openai-compatible-chat-c02-node-row", "c02-node-row-catalog", json!({"apiKey":"sk-c02"})),
        ("openai-compatible-chat-c02-override", "c02-override-catalog", json!({"apiKey":"sk-c02","providerSpecificData":{"baseUrl":override_base}})),
    ];
    for (provider, conn_id, data) in cases {
        let node_base = if conn_id == "c02-override-catalog" { &override_base } else { &base };
        f.repo.create_provider_node(provider, Some("openai-compatible"), Some("catalog"), &obj(json!({"prefix":"catalog","apiType":"chat","baseUrl":node_base}))).expect("node");
        f.insert_conn(provider, conn_id, 1, &data.to_string());
        let conn = f.repo.get_provider_connection_by_id(conn_id).expect("read connection").expect("connection");
        let got = live_catalog::resolve(&f.state, &conn, provider).await.expect("live catalog");
        assert_eq!(got.len(), 4);
        assert_eq!((got[0].id.as_str(), got[0].context_length, got[0].max_output, got[0].limits_authoritative), ("vendor/big", 1_000_000, 131_072, true));
        assert_eq!((got[1].id.as_str(), got[1].context_length, got[1].max_output, got[1].limits_authoritative), ("vendor/camel", 262_144, 32_000, true));
        assert_eq!((got[2].id.as_str(), got[2].context_length, got[2].max_output, got[2].limits_authoritative), ("vendor/limit", 512_000, 64_000, true));
        assert_eq!((got[3].id.as_str(), got[3].context_length, got[3].max_output, got[3].limits_authoritative), ("vendor/bare", 0, 0, false));
    }
    let requests = seen.lock();
    assert_eq!(requests.len(), 2);
    let requested_urls = requests.iter().map(|request| request.0.as_str()).collect::<std::collections::HashSet<_>>();
    let expected_urls = expected_paths.iter().map(String::as_str).collect::<std::collections::HashSet<_>>();
    assert_eq!(requested_urls, expected_urls);
    assert!(requests.iter().all(|request| !request.1.is_empty()), "default User-Agent must reach compatible catalog endpoint");
    assert_eq!(get_capabilities_detail_for_model("openai-compatible-chat-c02-node-row", "vendor/big").context_window, 1_000_000);
    assert_eq!(get_capabilities_detail_for_model("openai-compatible-chat-c02-node-row", "vendor/bare").context_window, 128_000);
    assert_eq!(get_capabilities_detail_for_model("openai-compatible-chat-c02-override", "vendor/big").context_window, 1_000_000);
    register_live_provider_token_limits("openai-compatible-chat-c02-node-row", std::collections::BTreeMap::new());
    register_live_provider_token_limits("openai-compatible-chat-c02-override", std::collections::BTreeMap::new());
}

// go: internal/handlers/chat/context_window_live_test.go::TestResolveLiveCatalog_PublishesTheProvidersOwnWindow
#[tokio::test]
async fn compatible_live_feed_publishes_its_declared_context_window() {
    let provider = "openai-compatible-chat-c02-live-window";
    register_live_provider_token_limits(provider, std::collections::BTreeMap::new());
    let (f, _) = compatible_live_catalog_fixture(provider, "c02-live-window", |_, _| {
        Reply::json(200, r#"{"data":[{"id":"qwen/qwen9-future","context_length":1000000,"top_provider":{"max_completion_tokens":32768}}]}"#)
    }).await;
    let conn = f.repo.get_provider_connection_by_id("c02-live-window").expect("read connection").expect("connection");
    let got = live_catalog::resolve(&f.state, &conn, provider).await.expect("live feed");
    assert_eq!(got[0].context_length, 1_000_000);
    let caps = get_capabilities_detail_for_model(provider, "qwen/qwen9-future");
    assert_eq!((caps.context_window, caps.max_output), (1_000_000, 32_768));
    register_live_provider_token_limits(provider, std::collections::BTreeMap::new());
}

// go: internal/handlers/chat/context_window_live_test.go::TestResolveLiveCatalog_DropsAWindowTheFeedStoppedStating
#[tokio::test]
async fn compatible_live_feed_removes_stale_model_window_after_refresh() {
    let provider = "openai-compatible-chat-c02-window-refresh";
    register_live_provider_token_limits(provider, std::collections::BTreeMap::new());
    let (f, upstream) = compatible_live_catalog_fixture(provider, "c02-window-refresh", |hit, _| {
        if hit == 1 {
            Reply::json(200, r#"{"data":[{"id":"qwen/qwen9-future","context_length":1000000,"top_provider":{"max_completion_tokens":32768}}]}"#)
        } else {
            Reply::json(200, r#"{"data":[{"id":"qwen/qwen9-flash","context_length":512000,"top_provider":{"max_completion_tokens":32768}}]}"#)
        }
    }).await;
    let conn = f.repo.get_provider_connection_by_id("c02-window-refresh").expect("read connection").expect("connection");
    live_catalog::resolve(&f.state, &conn, provider).await.expect("first live feed");
    assert_eq!(get_capabilities_detail_for_model(provider, "qwen/qwen9-future").context_window, 1_000_000);
    f.state.live_catalog.invalidate(provider);
    live_catalog::resolve(&f.state, &conn, provider).await.expect("refreshed live feed");
    assert_ne!(get_capabilities_detail_for_model(provider, "qwen/qwen9-future").context_window, 1_000_000);
    assert_eq!(get_capabilities_detail_for_model(provider, "qwen/qwen9-flash").context_window, 512_000);
    assert_eq!(upstream.hits(), 2);
    register_live_provider_token_limits(provider, std::collections::BTreeMap::new());
}

async fn compatible_live_catalog_fixture(
    provider: &str,
    conn_id: &str,
    script: impl Fn(usize, &Value) -> Reply + Send + Sync + 'static,
) -> (crate::common::Fixture, crate::common::Mock) {
    let upstream = spawn_mock(script).await;
    let f = fixture();
    let base = format!("{}/v1/chat/completions", upstream.url);
    f.repo.create_provider_node(
        provider,
        Some("openai-compatible"),
        Some("catalog"),
        &obj(json!({"prefix":"catalog","apiType":"chat","baseUrl":base})),
    ).expect("create compatible node");
    f.insert_conn(
        provider,
        conn_id,
        1,
        &json!({"apiKey":"sk-c02","providerSpecificData":{"baseUrl":base}}).to_string(),
    );
    (f, upstream)
}

// go: internal/handlers/chat/context_window_live_test.go::TestResolveLiveCatalog_DoesNotPublishAnEntryWithoutLimits
#[tokio::test]
async fn compatible_live_feed_without_limits_keeps_static_window() {
    let provider = "openai-compatible-chat-c02-window-bare";
    register_live_provider_token_limits(provider, std::collections::BTreeMap::new());
    let (f, _) = compatible_live_catalog_fixture(provider, "c02-window-bare", |_, _| {
        Reply::json(200, r#"{"data":[{"id":"qwen/qwen9-future","context_length":1000000,"top_provider":{"max_completion_tokens":32768}},{"id":"qwen/qwen9-bare","name":"No Limits"}]}"#)
    }).await;
    let conn = f.repo.get_provider_connection_by_id("c02-window-bare").expect("read connection").expect("connection");
    let got = live_catalog::resolve(&f.state, &conn, provider).await.expect("live feed");
    assert_eq!(got.len(), 2);
    assert_eq!(get_capabilities_detail_for_model(provider, "qwen/qwen9-future").context_window, 1_000_000);
    assert_ne!(get_capabilities_detail_for_model(provider, "qwen/qwen9-bare").context_window, 0);
    register_live_provider_token_limits(provider, std::collections::BTreeMap::new());
}

// go: internal/handlers/chat/compatible_base_url_test.go::TestChatRequestToVersionedCompatibleBaseURLLandsOnChatCompletions
#[tokio::test]
async fn compatible_chat_request_uses_versioned_chat_route() {
    let paths = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let captured = paths.clone();
    let app = Router::new().fallback(move |uri: Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes| {
        let captured = captured.clone();
        async move {
            captured.lock().push((uri.path().to_owned(), headers.get("authorization").and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned(), String::from_utf8_lossy(&body).into_owned()));
            axum::Json(json!({"id":"chatcmpl-1","object":"chat.completion","model":"auto","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("mock server"); });
    let base = format!("http://{address}/api/v1");
    let f = fixture();
    let provider = "openai-compatible-chat-c02-anyrouter";
    f.repo.create_provider_node(provider, Some("openai-compatible"), Some("AnyRouter"), &obj(json!({"prefix":"anyrouter","apiType":"chat","baseUrl":base.as_str()}))).expect("node");
    f.insert_conn(provider, "c02-anyrouter", 1, r#"{"apiKey":"sk-anyrouter"}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("anyrouter/auto")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let requests = paths.lock();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "/api/v1/chat/completions");
    assert_eq!(requests[0].1, "Bearer sk-anyrouter");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&requests[0].2).unwrap()["model"], "auto");
}

// go: internal/handlers/chat/connection_strategy_test.go::TestComboResolution_FromDashboardSettings
#[test]
fn combo_strategy_resolves_from_dashboard_settings() {
    let f = fixture();
    f.repo.create_combo(
        "c02-combo-settings",
        "c02-round-robin",
        Some("fallback"),
        r#"["deepseek/deepseek-chat","groq/llama-3-70b"]"#,
        "",
        "",
    ).expect("create combo");
    f.raw_settings(r#"{"comboStrategies":{"c02-round-robin":{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":3,"judgeModel":"openai/gpt-4o"}}}"#);
    let combo = f.repo.get_combo_by_name("c02-round-robin").expect("combo query").expect("combo");
    assert_eq!(combo.strategy, "round-robin");
    let target = busbar_chat::resolution::resolve_model(&f.state, "c02-round-robin").expect("resolve combo");
    assert_eq!(target.strategy, "round-robin");
    assert_eq!(target.sticky_limit, 3);
    assert_eq!(target.judge_model, "openai/gpt-4o");
}
// go: internal/handlers/chat/compatible_node_thinking_test.go::TestCompatibleNodeProviderThinking
// go: internal/handlers/chat/compatible_node_thinking_test.go::TestCompatibleNodeThinkingHistoryEcho
#[tokio::test]
async fn compatible_node_thinking_and_history_echo_follow_wire_dialects() {
    let provider = "openai-compatible-chat-amd";
    let hi = json!([{"role":"user","content":"hi"}]);
    // (settings, endpoint, request, thinking on the wire, reasoning_effort on the wire)
    let thinking_rows = [
        (r#"{"providerThinking":{"openai-compatible-chat-amd":{"mode":"off"}}}"#, json!({"model":"amd/my-custom-model","stream":false,"messages":hi}), false, None),
        (r#"{"providerThinking":{"openai-compatible-chat-amd":{"mode":"off"}}}"#, json!({"model":"amd/gpt-5","stream":false,"messages":hi}), false, Some("none")),
        ("{}", json!({"model":"amd/gpt-5","stream":false,"thinking":{"type":"enabled","budget_tokens":8000},"messages":hi}), false, Some("medium")),
    ];
    for (settings, request, want_thinking, want_effort) in thinking_rows {
        let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
        let f = fixture();
        let base = format!("{}/radeon/api/v1", upstream.url);
        f.repo.create_provider_node(provider, Some("openai-compatible"), Some("AMD"), &obj(json!({"prefix":"amd","apiType":"chat","baseUrl":base}))).expect("node");
        f.insert_conn(provider, "c02-amd", 1, &json!({"apiKey":"sk-amd-test","allowPrivateNetworking":true}).to_string());
        f.raw_settings(settings);
        let (status, _, response) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{response}");
        assert!(upstream.paths.lock()[0].ends_with("/radeon/api/v1/chat/completions"), "{:?}", upstream.paths.lock());
        let wire = upstream.bodies.lock()[0].clone();
        assert_eq!(wire.get("thinking").is_some(), want_thinking, "{request}: {wire}");
        assert_eq!(wire.get("reasoning_effort").and_then(Value::as_str), want_effort, "{request}: {wire}");
        assert_eq!(upstream.headers.lock()[0].get("authorization").map(String::as_str), Some("Bearer sk-amd-test"));
    }
    let echo_rows = [
        ("/chat/completions", json!({"model":"amd/my-custom-model","stream":false,"messages":[
            {"role":"user","content":"hi"},
            {"role":"assistant","content":"hello","reasoning_content":"let me consider"},
            {"role":"user","content":"again"}]})),
        ("/messages", json!({"model":"amd/my-custom-model","max_tokens":100,"thinking":{"type":"enabled","budget_tokens":8000},"messages":[
            {"role":"user","content":[{"type":"text","text":"hi"}]},
            {"role":"assistant","content":[{"type":"thinking","thinking":"let me consider","signature":"sig"},{"type":"text","text":"hello"}]},
            {"role":"user","content":[{"type":"text","text":"again"}]}]})),
    ];
    for (endpoint, request) in echo_rows {
        let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
        let f = fixture();
        let base = format!("{}/radeon/api/v1", upstream.url);
        f.repo.create_provider_node(provider, Some("openai-compatible"), Some("AMD"), &obj(json!({"prefix":"amd","apiType":"chat","baseUrl":base}))).expect("node");
        f.insert_conn(provider, "c02-amd", 1, &json!({"apiKey":"sk-amd-test","allowPrivateNetworking":true}).to_string());
        f.raw_settings("{}");
        let (status, _, response) = call(&f.app(), endpoint, &request).await;
        assert_eq!(status, axum::http::StatusCode::OK, "POST {endpoint}: {response}");
        let wire = upstream.bodies.lock()[0].clone();
        for message in wire["messages"].as_array().expect("messages") {
            for key in ["reasoning_content", "reasoning", "reasoning_details"] {
                assert!(message.get(key).is_none(), "assistant message echoes {key}; AMD answers 400 to the echo: {wire}");
            }
        }
    }
}

// go: internal/handlers/chat/context_compact_test.go::TestApplyTokenSavers_CompactFoldsAgedToolOutput
// go: internal/handlers/chat/context_compact_test.go::TestApplyTokenSavers_CompactOffLeavesHistoryIntact
// go: internal/handlers/chat/context_compact_test.go::TestApplyTokenSavers_CompactUnknownWindowIsNoop
#[tokio::test]
async fn compact_saver_folds_aged_tool_output_only_when_enabled_and_sized() {
    use busbar_chat::token_saver::{SaverRequest, apply_token_savers};
    let output = (0..900).map(|_| "diagnostic line from the old build log, padded to be a real payload\n").collect::<String>();
    let body = json!({"model":"gpt-3.5-turbo","messages":[
        {"role":"user","content":"run the build twice and compare"},
        {"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{\\\"command\\\":\\\"make build\\\"}"}}]},
        {"role":"tool","tool_call_id":"c1","name":"bash","content":output},
        {"role":"assistant","tool_calls":[{"id":"c2","type":"function","function":{"name":"bash","arguments":"{\\\"command\\\":\\\"make build\\\"}"}}]},
        {"role":"tool","tool_call_id":"c2","name":"bash","content":output},
        {"role":"user","content":"compare the two runs"}
    ]});
    let compact_config = TokenSaverConfig::new(false, false, false);
    compact_config.set_compact(true);
    let mut compacted = body.clone();
    let outcome = apply_token_savers(&compact_config, &mut compacted, SaverRequest {provider:"deepseek", model:"gpt-3.5-turbo", ..SaverRequest::default()}).await;
    assert_ne!(compacted, body);
    assert_eq!(compacted.to_string().matches("output compacted").count(), 1);
    assert_eq!(compacted["messages"][4]["content"], body["messages"][4]["content"]);
    assert!(outcome.orig_tokens > 0 && outcome.saved_tokens > 0);
    assert!((1..=100).contains(&outcome.saved_pct));

    let off_config = TokenSaverConfig::default();
    let mut unchanged = body.clone();
    let off = apply_token_savers(&off_config, &mut unchanged, SaverRequest {provider:"deepseek", model:"gpt-3.5-turbo", ..SaverRequest::default()}).await;
    assert_eq!(unchanged, body);
    assert_eq!((off.orig_tokens, off.saved_tokens, off.saved_pct), (0, 0, 0));

    let mut unknown = body.clone();
    let unknown_result = apply_token_savers(&compact_config, &mut unknown, SaverRequest {provider:"", model:"", ..SaverRequest::default()}).await;
    assert_eq!(unknown, body);
    assert_eq!((unknown_result.orig_tokens, unknown_result.saved_tokens, unknown_result.saved_pct), (0, 0, 0));
}

// go: internal/handlers/chat/connection_strategy_test.go::TestEndToEnd_RoundRobin_ComboAndProviderViaHTTP
#[tokio::test]
async fn combo_and_provider_round_robin_reaches_upstreams_over_http() {
    let first = spawn_mock(|_, _| Reply::ok("first model")).await;
    let second = spawn_mock(|_, _| Reply::ok("second model")).await;
    let provider_first = spawn_mock(|_, _| Reply::ok("first account")).await;
    let provider_second = spawn_mock(|_, _| Reply::ok("second account")).await;
    let f = fixture();
    f.upstream_conn("c02-provider-a", "c02-combo-a", 1, &first.url);
    f.upstream_conn("c02-provider-b", "c02-combo-b", 1, &second.url);
    f.combo("c02-combo-e2e", &["c02-provider-a/model-a", "c02-provider-b/model-b"], "fallback");
    f.raw_settings(r#"{"comboStrategies":{"c02-combo-e2e":{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":1}}}"#);
    for (expected, other) in [("first model", "second model"), ("second model", "first model"), ("first model", "second model")] {
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat("c02-combo-e2e")).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert!(body.contains(expected), "{body}");
        assert!(!body.contains(other), "{body}");
    }
    assert_eq!((first.hits(), second.hits()), (2, 1));

    f.upstream_conn("multiacc", "c02-account-a", 1, &provider_first.url);
    f.upstream_conn("multiacc", "c02-account-b", 2, &provider_second.url);
    f.raw_settings(r#"{"providerStrategies":{"multiacc":{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":1}}}"#);
    for (expected, hits) in [("first account", (1, 0)), ("second account", (1, 1)), ("first account", (2, 1))] {
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat("multiacc/some-model")).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert!(body.contains(expected), "{body}");
        assert_eq!((provider_first.hits(), provider_second.hits()), hits);
    }
}
// go: internal/handlers/chat/connection_strategy_test.go::TestComboExecution_RoundRobinRotation
#[test]
fn combo_round_robin_rotation_returns_expected_head_each_turn() {
    let state = ComboState::default();
    let models = ["deepseek/deepseek-chat", "groq/llama-3-70b", "openai/gpt-4o"].map(str::to_owned);
    let got = (0..4)
        .map(|_| {
            state
                .order("round-robin", &models, "c02-unique-round-robin", 1, true, "", &Default::default())[0]
                .clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        got,
        ["deepseek/deepseek-chat", "groq/llama-3-70b", "openai/gpt-4o", "deepseek/deepseek-chat"]
    );
}

// go: internal/handlers/chat/connection_strategy_test.go::TestHandleAccountFallback_RotatesUpstreamRequests
#[tokio::test]
async fn fallback_rotates_upstream_requests() {
    let first = spawn_mock(|_, _| Reply::ok("first")).await;
    let second = spawn_mock(|_, _| Reply::ok("second")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c02-deepseek-1", 1, &first.url);
    f.upstream_conn("deepseek", "c02-deepseek-2", 2, &second.url);
    f.raw_settings(r#"{"providerStrategies":{"deepseek":{"rotateStrategy":"round-robin","stickyRoundRobinLimit":1}}}"#);
    for _ in 0..2 {
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek-chat")).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    }
    assert_eq!(first.hits(), 1);
    assert_eq!(second.hits(), 1);
}

// go: internal/handlers/chat/compatible_node_lane_test.go::TestGetProviderConfig_AnthropicCompatibleNodeSpeaksClaude
// go: internal/handlers/chat/compatible_node_lane_test.go::TestMessagesCombo_AnthropicCompatibleMemberServesClaudeReply
// go: internal/handlers/chat/compatible_node_lane_test.go::TestGetProviderConfig_StampesDeclaredNodeFormat
#[tokio::test]
async fn anthropic_compatible_node_serves_claude_format_and_combo_reply() {
    let requests = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let captured = requests.clone();
    let app = Router::new().fallback(move |uri: Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes| {
        let captured = captured.clone();
        async move {
            captured.lock().push((uri.path().to_owned(), headers.get("authorization").and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned(), serde_json::from_slice::<serde_json::Value>(&body).expect("Claude request body")));
            axum::Json(json!({"id":"msg_01","type":"message","role":"assistant","model":"minimax-m3.1-flash","content":[{"type":"text","text":"hello from minimax"}],"stop_reason":"end_turn","usage":{"input_tokens":9,"output_tokens":4}}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("mock server"); });
    let upstream = format!("http://{address}");
    let f = fixture();
    let provider = "anthropic-compatible-c02";
    let base = format!("{upstream}/proxy/v1");
    let node_data = json!({"prefix":"acme","apiType":"messages","baseUrl":base});
    f.repo.create_provider_node(
        provider,
        Some("anthropic-compatible"),
        Some("Acme"),
        node_data.as_object().expect("node object"),
    ).expect("node");
    f.insert_conn(
        provider,
        "c02-anthropic-node",
        1,
        &json!({"apiKey":"sk-c02","providerSpecificData":{"baseUrl":format!("{upstream}/proxy/v1")}}).to_string(),
    );
    f.combo("c02-anthropic-combo", &["acme/minimax-m3.1-flash"], "fallback");
    let (status, _, body) = call(
        &f.app(),
        "/messages",
        &json!({"model":"c02-anthropic-combo","max_tokens":100,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert!(
        body.contains("hello from minimax"),
        "Claude message must pass through without OpenAI translation: {body}"
    );
    {
        let seen = requests.lock();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "/proxy/v1/messages");
        assert_eq!(seen[0].1, "Bearer sk-c02");
        assert_eq!(seen[0].2["max_tokens"], 100);
        assert_eq!(seen[0].2["messages"][0]["content"], "hi");
    }
    assert_eq!(
        busbar_chat::lanes::compat::compatible_node_format(provider),
        Some(busbar_providers::registry::ProviderFormat::Claude)
    );
    let mut attempt = busbar_chat::attempt::ExecutorAttempt::new(
        f.repo
            .get_provider_connection_by_id("c02-anthropic-node")
            .expect("read connection")
            .expect("connection"),
    );
    attempt.node = Some(busbar_chat::attempt::NodeRoute {
        node_type: "anthropic-compatible".into(),
        base_url: base,
        api_type: "messages".into(),
        prefix: "acme".into(),
    });
    attempt.state = Some(f.state.clone());
    attempt.session_id = "c02-claude-format".into();
    use busbar_chat::attempt::ModelAttempt;
    assert!(ModelAttempt::attempt(&attempt, busbar_chat::attempt::AttemptRequest {
        model: "minimax-m3.1-flash".into(),
        body: json!({"model":"minimax-m3.1-flash","max_tokens":100,"messages":[{"role":"user","content":"hi"}]}),
        stream: false,
        client_format: busbar_core::ClientFormat::Claude,
    }).await.is_ok());
    let upstream_calls = requests.lock();
    assert_eq!(upstream_calls.len(), 2);
    assert_eq!(upstream_calls[1].0, "/proxy/v1/messages");
    assert_eq!(upstream_calls[1].1, "Bearer sk-c02");
    assert_eq!(upstream_calls[1].2["max_tokens"], 100);
    drop(upstream_calls);
}

// go: internal/handlers/chat/commandcode_handler_test.go::TestForwardCommandcodeRequest_Success
// go: internal/handlers/chat/commandcode_handler_test.go::TestForwardCommandcodeRequest_StaticHeaders
// go: internal/handlers/chat/commandcode_handler_test.go::TestForwardCommandcodeRequest_NonStreamFoldsToJSON
// go: internal/handlers/chat/commandcode_handler_test.go::TestForwardCommandcodeRequest_UpstreamError
#[tokio::test]
async fn commandcode_requests_forward_and_adapt_upstream_replies() {
    let captured = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let request_capture = captured.clone();
    let app = Router::new().fallback(move |uri: Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes| {
        let request_capture = request_capture.clone();
        async move {
            request_capture.lock().push((uri.path().to_owned(), headers, serde_json::from_slice::<Value>(&body).expect("CommandCode request")));
            axum::Json(json!({"type":"text-delta","text":"commandcode response"}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("mock server"); });
    let upstream = format!("http://{address}");
    let f = fixture();
    f.insert_conn(
        "commandcode",
        "c02-commandcode-forward",
        1,
        &json!({"apiKey":"sk-c02","baseUrl":upstream,"allowPrivateNetworking":true,"headers":{"User-Agent":"custom-commandcode-c02/1.0"}}).to_string(),
    );
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({
            "model":"cmc/deepseek/deepseek-v4-flash",
            "max_tokens":1024,
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":"what is this?"}]
        }),
    ).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert!(body.contains("commandcode response"), "{body}");
    {
        let requests = captured.lock();
        assert_eq!(requests.len(), 1);
        let (path, headers, payload) = &requests[0];
        assert_eq!(path, "/alpha/generate");
        assert_eq!(headers.get("x-command-code-version").and_then(|value| value.to_str().ok()), Some("1.96.1"));
        assert_eq!(headers.get("x-cli-environment").and_then(|value| value.to_str().ok()), Some("production"));
        assert!(!headers.get("x-session-id").and_then(|value| value.to_str().ok()).unwrap_or_default().is_empty());
        assert_eq!(headers.get("user-agent").and_then(|value| value.to_str().ok()), Some("custom-commandcode-c02/1.0"));
        assert_eq!(payload["params"]["reasoning_effort"], "high");
        assert_eq!(payload["params"]["max_tokens"], 1024);
    }

    let non_stream = spawn_mock(|_, _| Reply::json(200, r#"{"type":"text-delta","text":"folded completion"}"#)).await;
    // One upstream per step: the earlier connections would keep winning on priority.
    f.exec("DELETE FROM providerConnections WHERE provider = 'commandcode'", vec![]);
    f.insert_conn(
        "commandcode",
        "c02-commandcode-nonstream",
        2,
        &json!({"apiKey":"sk-c02","baseUrl":non_stream.url,"allowPrivateNetworking":true}).to_string(),
    );
    let (status, headers, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"cmc/deepseek/deepseek-v4-flash","stream":false,"messages":[{"role":"user","content":"hi"}]}),
    ).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(headers.get("content-type").and_then(|value| value.to_str().ok()).unwrap_or_default().split(';').next(), Some("application/json"));
    let folded: Value = serde_json::from_str(&body).expect("non-stream response JSON");
    assert_eq!(folded["object"], "chat.completion");
    assert_eq!(folded["choices"][0]["message"]["content"], "folded completion");

    let upstream_error = spawn_mock(|_, _| Reply::json(401, r#"{"error":"unauthorized"}"#)).await;
    // One upstream per step: the earlier connections would keep winning on priority.
    f.exec("DELETE FROM providerConnections WHERE provider = 'commandcode'", vec![]);
    f.insert_conn(
        "commandcode",
        "c02-commandcode-unauthorized",
        3,
        &json!({"apiKey":"bad-key","baseUrl":upstream_error.url,"allowPrivateNetworking":true}).to_string(),
    );
    let (status, _, error) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"cmc/deepseek/deepseek-v4-flash","messages":[{"role":"user","content":"hi"}]}),
    ).await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED, "{error}");
    assert!(error.contains("unauthorized"), "{error}");
}

// go: internal/handlers/chat/commandcode_handler_test.go::TestForwardCommandcodeRequest_ImageAndReasoningEffort
#[tokio::test]
async fn commandcode_request_preserves_image_and_reasoning_effort() {
    let upstream = spawn_mock(|_, _| {
        Reply::json(200, "{\"type\":\"text-delta\",\"text\":\"ok\"}\n{\"type\":\"finish\",\"finishReason\":\"stop\"}\n")
            .header("content-type", "text/event-stream")
    }).await;
    let f = fixture();
    f.insert_conn(
        "commandcode",
        "c02-commandcode-image-effort",
        1,
        &json!({"apiKey":"sk-c02","baseUrl":upstream.url,"allowPrivateNetworking":true}).to_string(),
    );
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({
            "model":"cmc/deepseek/deepseek-v4-vision",
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":[
                {"type":"text","text":"what is this?"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgo="}}
            ]}]
        }),
    ).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let sent = &upstream.bodies.lock()[0];
    let params = &sent["params"];
    assert_eq!(params["reasoning_effort"], "high");
    let messages = params["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1);
    let content = messages[0]["content"].as_array().expect("content blocks");
    assert_eq!(content.len(), 2);
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["image"], "data:image/png;base64,iVBORw0KGgo=");
    assert_eq!(content[1]["mimeType"], "image/png");
}
