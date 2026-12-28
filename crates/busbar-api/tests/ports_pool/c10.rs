//! Batch of ported Go tests.

use crate::support::{call, state};
use busbar_db::repo::ProxyPoolData;
use serde_json::{Value, json};

fn seed_settings(state: &busbar_api::ApiState, settings: Value) {
    state.repo.update_settings_raw(settings.as_object().unwrap()).unwrap();
}

fn insert_pool(
    state: &busbar_api::ApiState,
    name: &str,
    url: &str,
    kind: &str,
    active: Option<bool>,
) -> String {
    state.repo.insert_proxy_pool_data(&ProxyPoolData {
        name: name.into(), proxy_url: url.into(), no_proxy: String::new(), r#type: kind.into(),
        strict_proxy: false, last_tested_at: None, last_error: None, is_active: active,
    }).unwrap()["id"].as_str().unwrap().to_owned()
}

// go: internal/handlers/dashboard/provider_overrides_test.go::TestProviderOverridesAliasAndCanonicalAreOneEntry
#[tokio::test]
async fn provider_override_alias_and_canonical_share_one_entry() {
    let (_file, state) = state();
    let saved = call(&state, "PUT", "/api/providers/ds/overrides", Some(r#"{"headers":{"X-Origin":"alias"}}"#)).await;
    assert_eq!(saved.status.as_u16(), 200, "{}", saved.text());
    let loaded = call(&state, "GET", "/api/providers/deepseek/overrides", None).await;
    assert_eq!(loaded.status.as_u16(), 200, "{}", loaded.text());
    assert_eq!(loaded.json()["headers"]["X-Origin"], "alias");
}

// go: internal/handlers/dashboard/provider_overrides_test.go::TestProviderOverridesRejectAuthAndFramingHeaders
#[tokio::test]
async fn provider_overrides_reject_auth_framing_and_malformed_headers() {
    let (_file, state) = state();
    for (name, body) in [
        ("authorization", r#"{"headers":{"Authorization":"Bearer stolen"}}"#),
        ("cookie", r#"{"headers":{"Cookie":"session=x"}}"#),
        ("host", r#"{"headers":{"Host":"evil.example"}}"#),
        ("content-type", r#"{"headers":{"Content-Type":"text/plain"}}"#),
        ("content-length", r#"{"headers":{"Content-Length":"0"}}"#),
        ("connection", r#"{"headers":{"Connection":"close"}}"#),
        ("transfer-encoding", r#"{"headers":{"Transfer-Encoding":"chunked"}}"#),
        ("injected newline", r#"{"headers":{"X-Ok":"a\r\nX-Evil: b"}}"#),
        ("space in name", r#"{"headers":{"X Bad":"v"}}"#),
        ("colon in name", r#"{"headers":{"X:Bad":"v"}}"#),
        ("malformed JSON", "{\"headers\":"),
    ] {
        let response = call(&state, "PUT", "/api/providers/deepseek/overrides", Some(body)).await;
        assert_eq!(response.status.as_u16(), 400, "{name}: {}", response.text());
    }
}

// go: internal/handlers/dashboard/provider_overrides_test.go::TestProviderOverridesRejectedWriteKeepsPrevious
#[tokio::test]
async fn rejected_provider_override_write_preserves_previous_headers() {
    let (_file, state) = state();
    let seeded = call(&state, "PUT", "/api/providers/deepseek/overrides", Some(r#"{"headers":{"X-Keep":"yes"}}"#)).await;
    assert_eq!(seeded.status.as_u16(), 200, "{}", seeded.text());
    let rejected = call(&state, "PUT", "/api/providers/deepseek/overrides", Some(r#"{"headers":{"Authorization":"Bearer stolen"}}"#)).await;
    assert_eq!(rejected.status.as_u16(), 400, "{}", rejected.text());
    let loaded = call(&state, "GET", "/api/providers/deepseek/overrides", None).await;
    assert_eq!(loaded.json()["headers"], json!({"X-Keep":"yes"}));
}

// go: internal/handlers/dashboard/provider_overrides_test.go::TestProviderOverridesSaveKeepsCapOverride
#[tokio::test]
async fn provider_override_save_preserves_cap_override() {
    let (_file, state) = state();
    seed_settings(&state, json!({"comboMemberAttemptCap":3,"providerOverrides":{"deepseek":{"comboMemberAttemptCap":1}}}));
    let saved = call(&state, "PUT", "/api/providers/deepseek/overrides", Some(r#"{"headers":{"X-Tenant":"acme"}}"#)).await;
    assert_eq!(saved.status.as_u16(), 200, "{}", saved.text());
    let entry = busbar_db::settings::get_settings(&state.db).unwrap().provider_overrides.remove("deepseek").unwrap();
    assert_eq!(entry.combo_member_attempt_cap, Some(1));
    assert_eq!(entry.headers["X-Tenant"], "acme");
}

// go: internal/handlers/dashboard/provider_overrides_test.go::TestProviderOverridesClearKeepsCapOverride
#[tokio::test]
async fn provider_override_clear_preserves_cap_override() {
    let (_file, state) = state();
    seed_settings(&state, json!({"providerOverrides":{"deepseek":{"headers":{"X-Tenant":"acme"},"comboMemberAttemptCap":2}}}));
    let cleared = call(&state, "PUT", "/api/providers/deepseek/overrides", Some(r#"{"headers":{}}"#)).await;
    assert_eq!(cleared.status.as_u16(), 200, "{}", cleared.text());
    let entry = busbar_db::settings::get_settings(&state.db).unwrap().provider_overrides.remove("deepseek").unwrap();
    assert!(entry.headers.is_empty());
    assert_eq!(entry.combo_member_attempt_cap, Some(2));
}

// go: internal/handlers/dashboard/proxypools_delete_test.go::TestDeleteProxyPoolBoundConflict
#[tokio::test]
async fn deleting_bound_pool_conflicts_then_allows_unbound_delete() {
    let (_file, state) = state();
    let created = call(&state, "POST", "/api/proxy-pools", Some(r#"{"name":"Test Pool","proxyUrl":"http://127.0.0.1:7890"}"#)).await;
    assert_eq!(created.status.as_u16(), 200, "{}", created.text());
    let pool_id = created.json()["id"].as_str().unwrap_or_default().to_owned();
    assert!(!pool_id.is_empty(), "created pool has no id: {}", created.text());
    let body = json!({"provider":"openai","authType":"apikey","name":"Bound Key","apiKey":"sk-test-123","proxyPoolId":pool_id});
    let bound = call(&state, "POST", "/api/connections", Some(&body.to_string())).await;
    assert_eq!(bound.status.as_u16(), 200, "{}", bound.text());
    let connection_id = bound.json()["id"].as_str().unwrap_or_default().to_owned();
    let conflict = call(&state, "DELETE", &format!("/api/proxy-pools/{pool_id}"), None).await;
    assert_eq!(conflict.status.as_u16(), 409, "{}", conflict.text());
    assert_eq!(conflict.json()["boundConnectionCount"], 1, "{}", conflict.text());
    let removed = call(&state, "DELETE", &format!("/api/connections/{connection_id}"), None).await;
    assert_eq!(removed.status.as_u16(), 200, "{}", removed.text());
    let deleted = call(&state, "DELETE", &format!("/api/proxy-pools/{pool_id}"), None).await;
    assert_eq!(deleted.status.as_u16(), 200, "{}", deleted.text());
}

// go: internal/handlers/dashboard/proxypools_rotation_bindings_test.go::TestProxyPoolBindings_RotationUsedPoolIsInUse
#[tokio::test]
async fn rotation_protects_pinned_and_unpinned_active_pools() {
    let (_file, state) = state();
    let pinned = insert_pool(&state, "pinned", "http://172.17.0.1:8001", "http", None);
    let rotated = insert_pool(&state, "rotated-only", "http://172.17.0.1:8002", "http", None);
    seed_settings(&state, json!({"providerStrategies":{"opencode":{"rotateStrategy":"round-robin","proxyPoolId":pinned}}}));
    for (name, id) in [("pinned", &pinned), ("rotated-only", &rotated)] {
        let response = call(&state, "DELETE", &format!("/api/proxy-pools/{id}"), None).await;
        assert_eq!(response.status.as_u16(), 409, "{name}: {}", response.text());
    }
}

// go: internal/handlers/dashboard/proxypools_rotation_bindings_test.go::TestProxyPoolBindings_PinnedAndRotatedCountsOnce
#[tokio::test]
async fn pinned_rotating_pool_counts_once() {
    let (_file, state) = state();
    let id = insert_pool(&state, "warp", "http://172.17.0.1:8001", "http", None);
    seed_settings(&state, json!({"providerStrategies":{"opencode":{"rotateStrategy":"round-robin","proxyPoolId":id}}}));
    let listed = call(&state, "GET", "/api/proxy-pools?includeUsage=true", None).await;
    assert_eq!(listed.status.as_u16(), 200, "{}", listed.text());
    let body = listed.json();
    let pools = body["proxyPools"].as_array().unwrap();
    assert_eq!(pools.len(), 1);
    assert_eq!(pools[0]["boundConnectionCount"], 1, "one pool is one binding however it is reached");
}

// go: internal/handlers/dashboard/proxypools_rotation_bindings_test.go::TestProxyPoolBindings_UnboundPoolStillDeletable
#[tokio::test]
async fn unbound_pool_is_deletable_without_rotation() {
    let (_file, state) = state();
    let spare = insert_pool(&state, "spare", "http://172.17.0.1:8003", "http", None);
    assert_eq!(call(&state, "DELETE", &format!("/api/proxy-pools/{spare}"), None).await.status.as_u16(), 200);
}

// go: internal/handlers/dashboard/proxypools_validation_test.go::TestHandleCreateProxyPool_ValidationErrors
#[tokio::test]
async fn proxy_pool_create_reports_validation_fields_and_reasons() {
    let (_file, state) = state();
    for (name, body, field, reasons) in [
        ("empty body", "   ", "", &["empty", "JSON object"][..]),
        ("malformed JSON", r#"{"name":"#, "name", &["malformed JSON", "byte"][..]),
        ("malformed root", "{invalid", "", &["malformed JSON", "byte"][..]),
        ("array root", r#"["socks5://127.0.0.1:40000"]"#, "", &["JSON object", "array"][..]),
        ("string root", r#""hello""#, "", &["JSON object", "string"][..]),
        ("null root", "null", "", &["JSON object", "null"][..]),
        ("isActive number", r#"{"name":"warp","proxyUrl":"socks5://127.0.0.1:40000","isActive":1}"#, "isActive", &["boolean", "number"][..]),
        ("strictProxy string", r#"{"name":"warp","proxyUrl":"socks5://127.0.0.1:40000","strictProxy":"true"}"#, "strictProxy", &["boolean", "string"][..]),
        ("name number", r#"{"name":42,"proxyUrl":"http://127.0.0.1:8080"}"#, "name", &["string", "number"][..]),
        ("noProxy array", r#"{"proxyUrl":"http://127.0.0.1:8080","noProxy":["localhost"]}"#, "noProxy", &["string", "array"][..]),
        ("urls string", r#"{"urls":"socks5://127.0.0.1:40000"}"#, "urls", &["array", "string"][..]),
        ("urls element number", r#"{"urls":["socks5://127.0.0.1:40000",123]}"#, "urls[1]", &["string", "number"][..]),
        ("missing URL", r#"{"name":"warp"}"#, "proxyUrl", &["is required"][..]),
        ("missing scheme", r#"{"name":"warp","proxyUrl":"127.0.0.1:40000"}"#, "proxyUrl", &["scheme and host"][..]),
        ("missing host", r#"{"name":"warp","proxyUrl":"http://:8080"}"#, "proxyUrl", &["scheme and host"][..]),
        ("socks4", r#"{"proxyUrl":"socks4://127.0.0.1:1080"}"#, "proxyUrl", &["unsupported proxy scheme", "socks4"][..]),
        ("quic", r#"{"proxyUrl":"quic://127.0.0.1:40000"}"#, "proxyUrl", &["unsupported proxy scheme", "quic"][..]),
        ("invalid type", r#"{"proxyUrl":"socks5://127.0.0.1:40000","type":"masque"}"#, "type", &["http, socks5, vercel, cloudflare, deno, netlify"][..]),
        ("socks mismatch", r#"{"proxyUrl":"http://127.0.0.1:8080","type":"socks5"}"#, "proxyUrl", &["socks5", "http"][..]),
        ("relay mismatch", r#"{"proxyUrl":"socks5://127.0.0.1:40000","type":"vercel"}"#, "proxyUrl", &["relay type", "http or https", "socks5"][..]),
        ("multiple URLs", r#"{"urls":["http://127.0.0.1:8001","http://127.0.0.1:8002"]}"#, "urls", &["single proxy URL"][..]),
        ("duplicate key", r#"{"proxyUrl":"http://127.0.0.1:8001","proxyUrl":"http://127.0.0.1:8002"}"#, "proxyUrl", &["duplicate"][..]),
    ] {
        let response = call(&state, "POST", "/api/proxy-pools", Some(body)).await;
        assert_eq!(response.status.as_u16(), 400, "{name}: {}", response.text());
        let error = &response.json()["error"];
        assert_eq!(error["code"], "bad_request", "{name}");
        assert_eq!(error["type"], "invalid_request_error", "{name}");
        if field.is_empty() { assert!(error.get("field").is_none(), "{name}: {error}"); }
        else { assert_eq!(error["field"], field, "{name}: {error}"); }
        let reason = error["reason"].as_str().unwrap_or_default();
        assert!(!reason.is_empty(), "{name}: {error}");
        for expected in reasons { assert!(reason.contains(expected), "{name}: {reason:?}"); }
        let message = error["message"].as_str().unwrap_or_default();
        assert!(message.contains(reason), "{name}: {message:?}");
        if !field.is_empty() { assert!(message.contains(field), "{name}: {message:?}"); }
    }
}

// go: internal/handlers/dashboard/proxypools_validation_test.go::TestHandleCreateProxyPool_ValidPayloads
#[tokio::test]
async fn proxy_pool_create_normalizes_valid_payloads_and_defaults() {
    let (_file, state) = state();
    for (body, name, url, kind, active, strict) in [
        (r#"{"name":"  warp-masque  ","proxyUrl":"  socks5://127.0.0.1:40000  ","strictProxy":true,"isActive":true}"#, "warp-masque", "socks5://127.0.0.1:40000", "socks5", true, true),
        (r#"{"proxyUrl":"socks5h://[::1]:40000"}"#, "Proxy Pool", "socks5h://[::1]:40000", "socks5", true, false),
        (r#"{"name":"disabled-pool","proxyUrl":"http://127.0.0.1:8080","isActive":false}"#, "disabled-pool", "http://127.0.0.1:8080", "http", false, false),
        (r#"{"name":"from-urls","urls":["socks5://127.0.0.1:40000"]}"#, "from-urls", "socks5://127.0.0.1:40000", "socks5", true, false),
        (r#"{"name":"round-trip","proxyUrl":"http://127.0.0.1:8888","createdAt":"2026-01-01T00:00:00Z","boundConnectionCount":3}"#, "round-trip", "http://127.0.0.1:8888", "http", true, false),
        (r#"{"name":"Vercel Edge","proxyUrl":"https://relay.example.com","type":"vercel"}"#, "Vercel Edge", "https://relay.example.com", "vercel", true, false),
    ] {
        let response = call(&state, "POST", "/api/proxy-pools", Some(body)).await;
        assert_eq!(response.status.as_u16(), 200, "{body}: {}", response.text());
        let row = response.json();
        assert_eq!(row["name"], name);
        assert_eq!(row["proxyUrl"], url);
        assert_eq!(row["type"], kind);
        assert_eq!(row["strictProxy"], strict);
        assert_eq!(row["isActive"], active);
        if name == "disabled-pool" {
            let stored = state.repo.get_proxy_pool(row["id"].as_str().unwrap()).unwrap().unwrap();
            assert!(!stored.is_active);
        }
    }
}

// go: internal/handlers/dashboard/proxypools_validation_test.go::TestHandleUpdateProxyPool_ValidationAndNotFound
#[tokio::test]
async fn proxy_pool_update_validates_and_preserves_existing_fields() {
    let (_file, state) = state();
    let id = insert_pool(&state, "Original", "http://127.0.0.1:8080", "http", None);
    for (name, item_id, body, field, reasons) in [
        ("wrong active type", id.as_str(), r#"{"isActive":1}"#, "isActive", &["boolean", "number"][..]),
        ("empty name", id.as_str(), r#"{"name":"   "}"#, "name", &["must not be empty"][..]),
        ("empty URL", id.as_str(), r#"{"proxyUrl":""}"#, "proxyUrl", &["must not be empty"][..]),
        ("bad type", id.as_str(), r#"{"type":"invalid"}"#, "type", &["http, socks5, vercel, cloudflare, deno, netlify"][..]),
        ("incompatible type", id.as_str(), r#"{"type":"socks5"}"#, "type", &["socks5", "http"][..]),
        ("not found", "does-not-exist", r#"{"isActive":false}"#, "", &[][..]),
    ] {
        let response = call(&state, "PUT", &format!("/api/proxy-pools/{item_id}"), Some(body)).await;
        assert_eq!(response.status.as_u16(), if name == "not found" { 404 } else { 400 }, "{name}: {}", response.text());
        if name != "not found" {
            let error = &response.json()["error"];
            assert_eq!(error["field"], field, "{name}: {error}");
            let reason = error["reason"].as_str().unwrap_or_default();
            for expected in reasons {
                assert!(reason.contains(expected), "{name}: {reason:?} missing {expected:?}");
            }
        }
    }
    let updated = call(&state, "PUT", &format!("/api/proxy-pools/{id}"), Some(r#"{"isActive":false}"#)).await;
    assert_eq!(updated.status.as_u16(), 200, "{}", updated.text());
    let stored = state.repo.get_proxy_pool(&id).unwrap().unwrap();
    assert!(!stored.is_active);
    assert_eq!(stored.name, "Original");
    assert_eq!(stored.urls, ["http://127.0.0.1:8080"]);
}

fn seed_route_row(state: &busbar_api::ApiState, id: &str, data: &str) {
    use busbar_db::usage::{RequestDetailWrite, UsageBundleWrite, UsageHistoryWrite};
    state
        .repo
        .write_usage_bundle(&UsageBundleWrite {
            history: UsageHistoryWrite {
                provider: "openai".into(),
                model: "gpt-5".into(),
                status: "success".into(),
                ..UsageHistoryWrite::default()
            },
            detail: Some(RequestDetailWrite { id: id.into(), data: data.as_bytes().to_vec() }),
            ..UsageBundleWrite::default()
        })
        .unwrap();
}

const ROUTE_EXPLAIN_COMBO_ROW: &str = concat!(
    r#"{"id":"1750000000-gpt-5","provider":"openai","model":"gpt-5","#,
    r#""requestedModel":"gpt-5","connectionId":"conn-1","account":"ops@example.com","combo":"fast","#,
    r#""cacheSource":"","status":"success","timestamp":"2026-12-18T00:00:00.000Z","#,
    r#""latency":{"ttft":120,"total":1234},"tokens":{"prompt_tokens":10,"completion_tokens":5},"#,
    r#""attempts":[{"connectionId":"conn-9","provider":"other","model":"m1","statusCode":429,"error":"rate limited","latencyMs":90}],"#,
    r#""routeDecision":[{"name":"Combo routing","value":"fast · strategy=cascade · candidates=2","status":"positive","weight":0.25,"contribution":0.25}]}"#,
);

// go: internal/handlers/dashboard/route_explain_test.go::TestHandleRouteDecisionReturnsRecordedFactors
#[tokio::test]
async fn route_decision_returns_recorded_factors_verbatim() {
    let (_file, state) = state();
    seed_route_row(&state, "1750000000-gpt-5", ROUTE_EXPLAIN_COMBO_ROW);
    let res = call(&state, "GET", "/api/routing/decisions/1750000000-gpt-5", None).await;
    assert_eq!(res.status.as_u16(), 200, "{}", res.text());
    let body = res.json();
    assert_eq!(body["requestId"], "1750000000-gpt-5");
    assert_eq!(body["routeType"], "combo");
    let summary = body["summary"].as_str().unwrap_or_default();
    for expected in ["fast", "openai/gpt-5"] {
        assert!(summary.contains(expected), "summary {summary:?} missing {expected:?}");
    }
    assert_eq!(body["model"], "gpt-5");
    assert_eq!(body["requestedModel"], "gpt-5");
    assert_eq!(body["provider"], "openai");
    assert_eq!(body["connectionId"], "conn-1");
    assert_eq!(body["status"], "success");
    assert_eq!(body["durationMs"], 1234);
    assert_eq!(body["combo"], "fast");
    assert_eq!(body["tokens"]["prompt_tokens"], 10);
    // The recorded factors come back verbatim: the no-drift contract.
    let factors = body["factors"].as_array().unwrap();
    assert_eq!(factors.len(), 1, "factors = {factors:?}, want the one recorded factor");
    assert_eq!(factors[0]["name"], "Combo routing");
    assert_eq!(factors[0]["value"], "fast · strategy=cascade · candidates=2");
    assert_eq!(factors[0]["status"], "positive");
    assert_eq!(factors[0]["weight"], 0.25);
    assert_eq!(factors[0]["contribution"], 0.25);
    let fallbacks = body["fallbacksTriggered"].as_array().unwrap();
    assert!(
        fallbacks.len() == 1 && fallbacks[0]["provider"] == "other" && fallbacks[0]["statusCode"] == 429,
        "fallbacksTriggered = {fallbacks:?}, want the 429 attempt"
    );
}

// go: internal/handlers/dashboard/route_explain_test.go::TestHandleRouteDecisionUnknownIDIs404
#[tokio::test]
async fn route_decision_for_an_unknown_id_is_404() {
    let (_file, state) = state();
    let res = call(&state, "GET", "/api/routing/decisions/never-recorded", None).await;
    assert_eq!(res.status.as_u16(), 404, "{}", res.text());
    assert!(res.text().contains("Routing decision not found"), "body = {}", res.text());
}

// go: internal/handlers/dashboard/route_explain_test.go::TestHandleRouteDecisionLegacyRowDerivesFactors
#[tokio::test]
async fn route_decision_for_a_legacy_row_derives_factors() {
    let (_file, state) = state();
    seed_route_row(
        &state,
        "1750000001-direct",
        r#"{"id":"1750000001-direct","provider":"openai","model":"gpt-5","requestedModel":"gpt-5","connectionId":"conn-1","status":"success","latency":{"ttft":10,"total":800},"tokens":{"prompt_tokens":7,"completion_tokens":3},"cacheSource":"semantic"}"#,
    );
    let res = call(&state, "GET", "/api/routing/decisions/1750000001-direct", None).await;
    assert_eq!(res.status.as_u16(), 200, "{}", res.text());
    let body = res.json();
    assert_eq!(body["routeType"], "direct");
    let want = [
        ("Direct routing", "neutral"),
        ("Provider target", "positive"),
        ("Request outcome", "positive"),
        ("Latency", "positive"),
        ("Cache", "positive"),
    ];
    let factors = body["factors"].as_array().unwrap();
    assert_eq!(factors.len(), want.len(), "factors = {factors:?}, want {want:?}");
    for factor in factors {
        let name = factor["name"].as_str().unwrap_or_default();
        let Some((_, status)) = want.iter().find(|(expected, _)| *expected == name) else {
            panic!("unexpected factor {name:?}");
        };
        assert_eq!(factor["status"], *status, "factor {name:?} status");
    }
}

// go: internal/handlers/dashboard/route_explain_test.go::TestHandleRouteDecisionResilienceSection
#[tokio::test]
async fn route_decision_reports_breaker_and_cooldown_gate_of_the_provider() {
    let (_file, state) = state();
    seed_route_row(&state, "1750000000-gpt-5", ROUTE_EXPLAIN_COMBO_ROW);
    let registry = &state.chat.resilience.registry;
    registry.reset_all_breakers();
    registry.reset_semaphores();
    registry
        .breaker_for_provider("openai", busbar_resilience::resilience::Options::default())
        .record_failure();
    state
        .chat
        .resilience
        .block_account("openai", "acct-1", "", std::time::Duration::from_secs(60));
    let res = call(&state, "GET", "/api/routing/decisions/1750000000-gpt-5", None).await;
    assert_eq!(res.status.as_u16(), 200, "{}", res.text());
    let body = res.json();
    let section = &body["resilience"];
    assert!(section.is_object(), "resilience section missing, body = {}", res.text());
    let found_breaker = section["breakers"].as_array().is_some_and(|items| items.iter().any(|item| item["name"] == "openai"));
    let found_gate = section["accountGates"].as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item["key"].as_str().unwrap_or_default().contains("openai")
                && item["blockedUntil"].as_str().is_some_and(|until| !until.is_empty())
        })
    });
    assert!(found_breaker && found_gate, "resilience section incomplete: breakers found={found_breaker}, cooldown gate found={found_gate} ({section})");
    registry.reset_all_breakers();
    registry.reset_semaphores();
}
