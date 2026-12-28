//! Batch of ported Go tests.

use serde_json::{Value, json};

use busbar_resilience::modelbreaker::{self, Options, State};
use crate::support::{call, state};

fn unique(label: &str) -> String {
    format!("c09-{label}-{}", uuid::Uuid::new_v4())
}

/// The breaker registry is process-wide and the bulk reset clears all of it, so the tests that read
/// or reset it run one at a time (Go calls `modelbreaker.ResetAll` around each of them).
static REGISTRY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn park_model(provider: &str, model: &str) -> std::sync::Arc<modelbreaker::Breaker> {
    let breaker = modelbreaker::breaker_for(
        provider,
        model,
        Options { failure_threshold: 1, cooldowns_before_disable: 1, ..Options::default() },
    );
    breaker.record_failure();
    assert_eq!(breaker.state(), State::Disabled);
    breaker
}

// go: internal/handlers/dashboard/model_breaker_test.go::TestHandleGetModelBreakers_OrdersHeldBackFirst
#[tokio::test]
async fn model_breakers_put_disabled_pairs_before_healthy_pairs() {
    let _registry = REGISTRY.lock().await;
    let (_file, state) = state();
    let provider = unique("breaker-order");
    let bad = unique("bad-model");
    let healthy = unique("healthy-model");
    let breaker = park_model(&provider, &bad);
    modelbreaker::breaker_for(&provider, &healthy, Options::default());

    let response = call(&state, "GET", "/api/model-breakers", None).await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    let models = response.json()["models"].as_array().unwrap().clone();
    assert!(!models.is_empty());
    let bad_row = models.iter().position(|row| row["provider"] == provider && row["model"] == bad).unwrap();
    let healthy_row = models.iter().position(|row| row["provider"] == provider && row["model"] == healthy).unwrap();
    assert!(models[..=bad_row].iter().all(|row| row["state"] == "disabled"));
    assert!(models[bad_row + 1..].iter().all(|row| row["state"] != "disabled"));
    assert_eq!(models[bad_row]["state"], "disabled");
    assert_eq!(models[healthy_row]["state"], "closed");
    breaker.reset();
}

// go: internal/handlers/dashboard/model_breaker_test.go::TestHandleResetModelBreaker_ReopensDisabledPair
#[tokio::test]
async fn reset_model_breaker_reopens_disabled_pair() {
    let _registry = REGISTRY.lock().await;
    let (_file, state) = state();
    let provider = unique("breaker-reset");
    let model = unique("model");
    let breaker = park_model(&provider, &model);
    assert_eq!(breaker.status().cooldowns, 1, "test setup: the pair climbed an escalation step");

    let response = call(&state, "POST", &format!("/api/model-breakers/{provider}/{model}/reset"), None).await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    assert_eq!(breaker.state(), State::Closed);
    // The escalation is dropped, not just the state: the next cooldown is the base again.
    let status = breaker.status();
    assert_eq!((status.failures, status.cooldowns), (0, 0), "{status:?}");
}

// go: internal/handlers/dashboard/model_breaker_test.go::TestHandleResetAllModelBreakers
#[tokio::test]
async fn reset_all_model_breakers_reopens_disabled_pairs() {
    let _registry = REGISTRY.lock().await;
    let (_file, state) = state();
    let provider = unique("breaker-reset-all");
    let disabled = park_model(&provider, &unique("disabled"));
    let healthy = modelbreaker::breaker_for(&provider, &unique("healthy"), Options::default());

    let response = call(&state, "POST", "/api/model-breakers/reset", None).await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    assert_eq!(disabled.state(), State::Closed);
    assert_eq!(healthy.state(), State::Closed);
}


// go: internal/handlers/dashboard/model_caps_override_test.go::TestModelCapsOverrideRoundTrip
#[tokio::test]
async fn model_caps_override_round_trip_persists_and_clears() {
    let (_file, state) = state();
    let path = "/api/providers/antigravity/models/claude-sonnet-4/caps";
    let initial = call(&state, "GET", path, None).await;
    assert_eq!(initial.status, axum::http::StatusCode::OK);
    assert_eq!(initial.json()["capsOverride"], json!({}));
    assert_eq!(initial.json()["fields"].as_array().unwrap().len(), 12);
    let saved = call(&state, "PUT", path, Some(r#"{"capsOverride":{"vision":true,"contextWindow":200000}}"#)).await;
    assert_eq!(saved.status, axum::http::StatusCode::OK);
    assert_eq!(saved.json()["capsOverride"]["vision"], true);
    assert_eq!(saved.json()["capsOverride"]["contextWindow"], 200000);
    let row = state.repo.get_model_cap_override("antigravity", "claude-sonnet-4").unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&row.caps_override).unwrap(), json!({"vision":true,"contextWindow":200000}));
    let cleared = call(&state, "PUT", path, Some(r#"{"capsOverride":{}}"#)).await;
    assert_eq!(cleared.status, axum::http::StatusCode::OK);
    assert!(state.repo.get_model_cap_override("antigravity", "claude-sonnet-4").unwrap().is_none());
}

// go: internal/handlers/dashboard/model_caps_override_test.go::TestModelCapsOverrideRejectsBadPayload
#[tokio::test]
async fn model_caps_override_rejects_malformed_and_non_object_payloads() {
    let (_file, state) = state();
    for (name, body) in [("malformed JSON", r#"{"capsOverride":"#), ("not an object", "[]")] {
        let response = call(&state, "PUT", "/api/providers/openai/models/gpt-4o/caps", Some(body)).await;
        assert_eq!(response.status, axum::http::StatusCode::BAD_REQUEST, "{name}: {}", response.text());
    }
}

// go: internal/handlers/dashboard/model_caps_override_test.go::TestModelCapsOverrideUnescapesModelSegment
#[tokio::test]
async fn model_caps_override_reports_decoded_model_segment() {
    let (_file, state) = state();
    state.repo.set_model_cap_override("opencode", "claude-x", r#"{"vision":true}"#).unwrap();
    let response = call(&state, "GET", "/api/providers/opencode/models/vendor%2Fclaude-x%3Afree/caps", None).await;
    assert_eq!(response.status, axum::http::StatusCode::OK, "{}", response.text());
    assert_eq!(response.json()["model"], "vendor/claude-x:free");
}

// go: internal/handlers/dashboard/playground_test.go::TestHandlePlaygroundChat_RejectsExpiredAPIKey
#[tokio::test]
async fn playground_rejects_expired_api_key() {
    let (_file, state) = state();
    let id = unique("expired-playground");
    state.repo.create_api_key(busbar_db::repo::CreateApiKeyParams {
        id: id.clone(), key: format!("sk-{}", unique("expired-key")), name: Some("expired".into()),
        machine_id: None, key_display: None, token_quota: 0, context_limit: 0,
    }).unwrap();
    let expired_at = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    state.repo.set_api_key_expiry(&id, &expired_at).unwrap();
    let body = serde_json::json!({"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"keyId":id}).to_string();
    let response = call(&state, "POST", "/api/playground/chat", Some(&body)).await;
    assert_eq!(response.status, axum::http::StatusCode::BAD_REQUEST, "{}", response.text());
    assert!(response.text().to_ascii_lowercase().contains("expired"), "{}", response.text());
}
#[tokio::test]
async fn playground_refuses_keys_busbar_restricts() {
    let (_file, state) = state();
    let id = unique("restricted-playground");
    state.repo.create_api_key(busbar_db::repo::CreateApiKeyParams {
        id: id.clone(), key: format!("sk-{}", unique("restricted-key")), name: None,
        machine_id: None, key_display: None, token_quota: 0, context_limit: 0,
    }).unwrap();
    let body = serde_json::json!({"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"keyId":id}).to_string();
    for rule in ["accessRestricted=1", r#"accessRestricted=0, allowedEndpoints='["models"]'"#] {
        state.db.with(|conn| {
            conn.execute_batch(&format!("UPDATE apiKeys SET {rule}"))
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        }).unwrap();
        let response = call(&state, "POST", "/api/playground/chat", Some(&body)).await;
        assert_eq!(response.status, axum::http::StatusCode::FORBIDDEN, "{rule}: {}", response.text());
    }
}

// Go answers a failed key lookup like a missing key (its nil-repo 503 has no Rust analogue: `ApiState::repo` is never absent).
#[tokio::test]
async fn playground_treats_a_failed_key_lookup_as_an_unknown_key() {
    let (_file, state) = state();
    state.db.with(|conn| {
        conn.execute("DROP TABLE apiKeys", []).map(|_| ()).map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).unwrap();
    let response = call(
        &state,
        "POST",
        "/api/playground/chat",
        Some(r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"keyId":"key-1"}"#),
    )
    .await;
    assert_eq!(response.status, axum::http::StatusCode::BAD_REQUEST, "{}", response.text());
    assert!(response.text().contains("unknown or inactive key"), "{}", response.text());
}


// go: internal/handlers/dashboard/probe_relay_test.go::TestProbeRelayClient_RoutesThroughTheRelay
#[tokio::test]
async fn edge_relay_receives_provider_target_and_path() {
    use axum::{Router, http::Request, response::IntoResponse};
    use std::sync::{Arc, Mutex};

    let seen = Arc::new(Mutex::new(None));
    let app = Router::new().fallback({
        let seen = seen.clone();
        move |request: Request<axum::body::Body>| {
            let seen = seen.clone();
            async move {
                *seen.lock().unwrap() = Some((
                    request.headers().get("x-relay-target").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned(),
                    request.headers().get("x-relay-path").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned(),
                    request.uri().to_string(),
                    request.headers().get("host").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned(),
                ));
                "ok".into_response()
            }
        }
    });
    let (_file, state) = state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let pool_data = busbar_db::repo::Obj::from_iter([("type".into(), json!("vercel")), ("proxyUrl".into(), json!(relay)), ("urls".into(), json!([relay.clone()]))]);
    let pool_id = state.repo.insert_proxy_pool(&pool_data).unwrap();
    let connection = busbar_db::repo::Obj::from_iter([("apiKey".into(), json!("test-key")), ("providerSpecificData".into(), json!({"baseUrl":"https://api.openai.com/v1","proxyPoolId":pool_id}))]);
    state.repo.create_provider_connection("c09-relay-probe", "openai-compatible-chat-c09", "compatible", "relay", None, &connection).unwrap();
    let response = call(&state, "POST", "/api/connections/c09-relay-probe/test", None).await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    assert_eq!(response.json()["valid"], true);
    let seen = seen.lock().unwrap().clone().unwrap();
    assert_eq!(seen.0, "https://api.openai.com");
    assert_eq!(seen.1, "/v1/models");
    assert_eq!(seen.2, "/");
    assert_ne!(seen.3, "api.openai.com");
}

// go: internal/handlers/dashboard/probe_relay_test.go::TestProbeRelayClient_KeepsRelayScheme
#[tokio::test]
async fn relay_url_keeps_its_configured_scheme() {
    let (_file, state) = state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    let app = axum::Router::new().fallback(move || {
        let counted = counted.clone();
        async move {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            axum::http::StatusCode::OK
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let relay = format!("http://{address}");
    let pool_data = busbar_db::repo::Obj::from_iter([("type".into(), json!("vercel")), ("proxyUrl".into(), json!(relay)), ("urls".into(), json!([format!("http://{address}")]))]);
    let pool_id = state.repo.insert_proxy_pool(&pool_data).unwrap();
    let connection = busbar_db::repo::Obj::from_iter([("apiKey".into(), json!("test-key")), ("providerSpecificData".into(), json!({"baseUrl":"http://provider.internal/v1","proxyPoolId":pool_id}))]);
    state.repo.create_provider_connection("c09-relay-scheme", "openai-compatible-chat-c09", "compatible", "relay", None, &connection).unwrap();
    let response = call(&state, "POST", "/api/connections/c09-relay-scheme/test", None).await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    assert_eq!(response.json()["valid"], true);
    assert!(
        hits.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "the probe did not reach the relay over its own plain-http scheme"
    );
}

// go: internal/handlers/dashboard/probe_relay_test.go::TestSplitRelayTarget
#[test]
fn relay_target_headers_split_origin_from_path_and_query() {
    let cases = [
        ("https://api.openai.com/v1/models", "https://api.openai.com", "/v1/models"),
        ("https://api.openai.com", "https://api.openai.com", "/"),
        ("https://api.openai.com/v1/models?limit=5", "https://api.openai.com", "/v1/models?limit=5"),
        ("https://opencode.ai/zen/v1/usage", "https://opencode.ai", "/zen/v1/usage"),
    ];
    for (raw, origin, path) in cases {
        let mut headers = Vec::new();
        let dialled = busbar_chat::egress::apply_relay("http://relay.local", raw, &mut headers);
        assert_eq!(dialled, "http://relay.local", "{raw}: the relay is what gets dialled");
        assert_eq!(headers.iter().find(|(name, _)| name == "x-relay-target").unwrap().1, origin, "{raw}");
        assert_eq!(headers.iter().find(|(name, _)| name == "x-relay-path").unwrap().1, path, "{raw}");
    }
    for raw in ["not a url", ""] {
        let mut headers = Vec::new();
        busbar_chat::egress::apply_relay("http://relay.local", raw, &mut headers);
        assert!(headers.is_empty());
    }
}

// go: internal/handlers/dashboard/probe_relay_test.go::TestNewProbeRelayClient_RejectsUnusableInput
#[tokio::test]
async fn unusable_edge_relay_inputs_never_dial_provider_directly() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    for (case, relay, upstream) in [
        ("missing relay", "", "http://provider.invalid/v1"),
        ("missing upstream", "http://127.0.0.1:1", ""),
        ("invalid upstream", "http://127.0.0.1:1", "garbage"),
    ] {
        let (_file, state) = state();
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new().fallback(move || {
            let hits = counted.clone();
            async move { hits.fetch_add(1, Ordering::SeqCst); axum::http::StatusCode::OK }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let pool_data = busbar_db::repo::Obj::from_iter([
            ("type".into(), json!("vercel")),
            ("proxyUrl".into(), json!(relay)),
            ("urls".into(), json!([relay])),
        ]);
        let pool_id = state.repo.insert_proxy_pool(&pool_data).unwrap();
        let connection = busbar_db::repo::Obj::from_iter([
            ("apiKey".into(), json!("test-key")),
            ("providerSpecificData".into(), json!({"baseUrl":if case == "missing upstream" { upstream.to_owned() } else { format!("http://{address}/v1") },"proxyPoolId":pool_id})),
        ]);
        state.repo.create_provider_connection("c09-unusable-relay", "openai-compatible-chat-c09", "compatible", "relay", None, &connection).unwrap();
        let response = call(&state, "POST", "/api/connections/c09-unusable-relay/test", None).await;
        assert_eq!(response.status, axum::http::StatusCode::OK, "{case}");
        assert_eq!(response.json()["valid"], false, "{case}");
        assert_eq!(hits.load(Ordering::SeqCst), 0, "{case}: never dial provider directly");
    }
}

// go: internal/handlers/dashboard/probe_relay_test.go::TestEdgeRelayPoolTypesAreClassifiedOnce
#[test]
fn edge_relay_pool_types_are_classified_once() {
    for pool_type in ["vercel", "cloudflare", "deno", "netlify"] {
        let pool: busbar_db::repo::ProxyPool = serde_json::from_value(json!({"type":pool_type})).unwrap();
        assert!(pool.is_edge_relay(), "{pool_type}");
    }
    for pool_type in ["http", "", "socks5"] {
        let pool: busbar_db::repo::ProxyPool = serde_json::from_value(json!({"type":pool_type})).unwrap();
        assert!(!pool.is_edge_relay(), "{pool_type}");
    }
    let missing: Option<busbar_db::repo::ProxyPool> = None;
    assert!(!missing.as_ref().is_some_and(busbar_db::repo::ProxyPool::is_edge_relay));
}
