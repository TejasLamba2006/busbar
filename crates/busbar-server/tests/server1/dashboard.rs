use crate::common::*;
use axum::http::Method;
use serde_json::{Value, json};

async fn list_connections(env: &Env) -> Vec<Value> {
    let res = env.get("/api/connections").await;
    res.assert_status(200);
    res.json().as_array().cloned().expect("connection list")
}

fn find<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("connection {id} is not in the list {rows:?}"))
}

// go: internal/integration/dashboard_test.go::TestConnectionLifecycle
#[tokio::test]
async fn connection_lifecycle() {
    let env = Env::new();
    let created = env
        .post(
            "/api/connections",
            &json!({"provider": "deepseek", "authType": "apikey", "name": "DeepSeek Primary",
                    "apiKey": "sk-deepseek-secret", "priority": 1}),
        )
        .await;
    created.assert_status(200);
    let out = created.json();
    let id = out["id"].as_str().unwrap_or_default().to_owned();
    assert!(
        out["status"] == "ok" && !id.is_empty(),
        "{}",
        created.trunc()
    );

    let rows = list_connections(&env).await;
    let found = find(&rows, &id);
    assert_eq!(found["provider"], "deepseek");
    assert_eq!(found["name"], "DeepSeek Primary");
    assert_eq!(found["isActive"], 1);
    assert_eq!(found["priority"], 1);
    let listing = env.get("/api/connections").await;
    assert!(
        !listing.text().contains("sk-deepseek-secret"),
        "{}",
        listing.trunc()
    );

    env.put(
        &format!("/api/connections/{id}"),
        &json!({"provider": "deepseek", "authType": "apikey", "name": "DeepSeek Renamed",
                "apiKey": "sk-deepseek-secret", "priority": 1}),
    )
    .await
    .assert_status(200);
    let rows = list_connections(&env).await;
    assert_eq!(find(&rows, &id)["name"], "DeepSeek Renamed");

    env.delete(&format!("/api/connections/{id}"))
        .await
        .assert_status(200);
    let rows = list_connections(&env).await;
    assert!(
        rows.iter().all(|row| row["id"] != id.as_str()),
        "{id} still listed"
    );
}

// go: internal/integration/dashboard_test.go::TestConnectionNameConflictIsRefused
#[tokio::test]
async fn connection_name_conflict_is_refused() {
    let env = Env::new();
    let first = env
        .post(
            "/api/connections",
            &json!({"provider": "deepseek", "authType": "apikey", "name": "Primary", "apiKey": "sk-first"}),
        )
        .await;
    first.assert_status(200);
    let first_id = first.json()["id"].as_str().unwrap_or_default().to_owned();

    let second = env
        .post(
            "/api/connections",
            &json!({"provider": "deepseek", "authType": "apikey", "name": "Primary", "apiKey": "sk-second"}),
        )
        .await;
    second.assert_status(409);
    let conflict = second.json();
    assert_eq!(conflict["code"], "PROVIDER_NAME_CONFLICT");
    assert_eq!(conflict["existingId"], first_id.as_str());

    env.post(
        "/api/connections",
        &json!({"provider": "deepseek", "authType": "apikey", "name": "Primary",
                "apiKey": "sk-second", "allowOverwrite": true}),
    )
    .await
    .assert_status(200);
    let rows = list_connections(&env).await;
    find(&rows, &first_id);
    let count = rows
        .iter()
        .filter(|row| row["provider"] == "deepseek")
        .count();
    assert_eq!(count, 1, "an overwrite must replace, not append");
}

// go: internal/integration/dashboard_test.go::TestConnectionValidationRejectsAnIncompletePayload
#[tokio::test]
async fn connection_validation_rejects_an_incomplete_payload() {
    let env = Env::new();
    let res = env
        .post("/api/connections", &json!({"name": "No Provider"}))
        .await;
    res.assert_status(400);
    assert!(res.error_message().contains("provider"), "{}", res.trunc());
    assert!(list_connections(&env).await.is_empty());
}

// go: internal/integration/dashboard_restart_route_test.go::TestDashboardRestartRouteIsMounted
#[tokio::test]
async fn dashboard_restart_route_is_mounted() {
    let env = Env::new();
    let res = env
        .req(Method::POST, "/api/system/restart")
        .json(&json!({}))
        .api_key("")
        .header(busbar_auth::CLI_TOKEN_HEADER, &env.state.auth.cli_token)
        .send()
        .await;
    assert_ne!(
        res.status, 404,
        "the route is missing from the dashboard routes"
    );
    res.assert_status(400);
}

// go: internal/integration/dashboard_restart_route_test.go::TestDashboardRestartRejectsEngineAPIKey
#[tokio::test]
async fn dashboard_restart_rejects_engine_api_key() {
    let env = Env::new();
    env.req(axum::http::Method::POST, "/api/system/restart")
        .api_key(&env.api_key)
        .json(&json!({"confirm": "restart"}))
        .send()
        .await
        .assert_status(401);
}

// go: internal/integration/dashboard_restart_route_test.go::TestDashboardRestartRejectsAnonymousCaller
#[tokio::test]
async fn dashboard_restart_rejects_anonymous_caller() {
    let env = Env::new();
    env.req(Method::POST, "/api/system/restart")
        .json(&json!({"confirm": "restart"}))
        .no_auth()
        .send()
        .await
        .assert_status(401);
}

// go: internal/handlers/health_payload_test.go::TestHealthPayloadReportsStallCounters
#[tokio::test]
async fn health_payload_reports_stall_counters() {
    let env = Env::new();
    let res = env.get("/health").await;
    res.assert_status(200);
    let payload = res.json();
    assert_eq!(payload["status"], "ok");
    let stall = payload["stall"].as_object().expect("health stall counters");
    assert!(stall["count"].as_i64().is_some_and(|count| count >= 0));
    assert!(stall["maxMs"].as_i64().is_some_and(|max_ms| max_ms >= 0));
}

// go: internal/handlers/health_payload_test.go::TestDashboardHealthNodesRoute
#[tokio::test]
async fn dashboard_health_nodes_route() {
    let env = Env::new();
    let res = env.get("/api/health/nodes").await;
    res.assert_status(200);
    assert!(res.json()["localNodes"].is_array());
}

// go: internal/handlers/health_drain_test.go::TestHealthAnswers503OnceTheDrainHasBegun
#[tokio::test]
async fn health_answers_503_once_the_drain_has_begun() {
    let env = Env::new();
    env.state
        .draining
        .store(true, std::sync::atomic::Ordering::SeqCst);
    for path in ["/health", "/api/health"] {
        let res = env.get(path).await;
        res.assert_status(503);
        assert_eq!(res.header("access-control-allow-origin"), "*");
    }
}

// go: internal/integration/lease_routes_test.go::TestLeaseRoutesAreMountedOnTheRealRouter
#[tokio::test]
async fn lease_routes_are_mounted_on_the_real_router() {
    let env = Env::new();
    let absent = env.dir.path().join("no-desktop-install");
    let absent = absent.to_str().expect("utf-8 path");

    let res = env
        .get(&format!(
            "/api/oauth/minimax-code/lease-status?data_dir={absent}"
        ))
        .await;
    res.assert_status(200);
    assert!(res.text().contains(r#""found":false"#), "{}", res.trunc());

    let res = env
        .post(
            "/api/oauth/minimax-code-global/lease-connect",
            &json!({"dataDir": absent}),
        )
        .await;
    res.assert_status(409);
    assert!(res.text().contains("BROKER_UNAVAILABLE"), "{}", res.trunc());
    assert!(res.text().contains("dataDir"), "{}", res.trunc());

    env.get("/api/oauth/codex/lease-status")
        .await
        .assert_status(400);
    env.req(Method::POST, "/api/oauth/claude/lease-connect")
        .raw(r#"{"dataDir":"/tmp"}"#)
        .send()
        .await
        .assert_status(400);
}

// go: internal/handlers/autoclaw_prod_routes_test.go::TestSetupServerRouter_AutoClawCheckinRoutesAreLive
#[tokio::test]
async fn autoclaw_checkin_routes_are_live() {
    let env = Env::new();
    for (method, path) in [
        (Method::GET, "/api/autoclaw/checkins"),
        (Method::POST, "/api/autoclaw/checkins/autoclaw-missing"),
    ] {
        let res = env.req(method.clone(), path).json(&json!({})).send().await;
        if path.ends_with("/autoclaw-missing") {
            assert_eq!(res.status, 404);
            assert!(
                res.text().contains("connection not found"),
                "{}",
                res.trunc()
            );
        } else {
            assert_ne!(res.status, 404, "{method} {path}: {}", res.trunc());
        }
    }
}

// go: internal/handlers/skills_prod_routes_test.go::TestSetupServerRouter_SkillsRoutesAreLive
#[tokio::test]
async fn skills_routes_are_live() {
    let env = Env::new();
    for path in ["/api/skills/search?q=skills", "/api/skills/featured"] {
        let res = env.get(path).await;
        assert_ne!(res.status, 404, "GET {path}: {}", res.trunc());
    }
}

// go: internal/handlers/semantic_cache_wiring_test.go::TestSetupRoutes_ReturnsTheEngineHandler
#[tokio::test]
async fn semantic_cache_entries_route_is_mounted() {
    let env = Env::new();
    let res = env.get("/api/cache/entries").await;
    assert_ne!(res.status, 404, "route missing: {}", res.trunc());
}

// Go `HandleGetCacheEntries` / `HandleDeleteCache` act on the cache the chat path serves from:
// a dashboard delete must also evict the in-memory entry, not only the database row.
#[tokio::test]
async fn dashboard_cache_routes_act_on_the_serving_cache() {
    use busbar_policy::semanticcache::LookupCtx;
    let env = Env::new();
    let cache = &env.state.chat.semantic_cache;
    env.state
        .chat
        .semantic_cache_enabled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let ctx = LookupCtx::default();
    let request = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
    cache
        .store(&ctx, &request, br#"{"choices":[]}"#, "")
        .expect("store");
    assert!(cache.lookup(&ctx, &request).is_some());

    let listed = env.get("/api/cache/entries?model=gpt-4o").await;
    listed.assert_status(200);
    let body = listed.json();
    assert_eq!(body["pagination"]["total"], 1, "{}", listed.trunc());
    assert_eq!(body["entries"][0]["model"], "gpt-4o");
    assert_eq!(body["entries"][0]["hit_count"], 1);

    let deleted = env.delete("/api/cache?model=gpt-4o").await;
    deleted.assert_status(200);
    assert_eq!(deleted.json()["count"], 1, "{}", deleted.trunc());
    assert!(cache.lookup(&ctx, &request).is_none());
}

// go: internal/handlers/router_test.go::TestSetupRoutes_AudioTranslationsRegistered
#[tokio::test]
async fn audio_translations_routes_are_mounted() {
    let env = Env::new();
    for path in ["/v1/audio/translations", "/audio/translations"] {
        let res = env.req(Method::POST, path).raw("").send().await;
        assert_ne!(res.status, 404, "POST {path}: {}", res.trunc());
    }
}

// go: internal/handlers/router_test.go::TestSetupRoutes_MeSelfServiceRegistered
#[tokio::test]
async fn me_self_service_routes_are_mounted() {
    let env = Env::new();
    for path in [
        "/me/status",
        "/v1/me/status",
        "/me/sessions",
        "/v1/me/sessions",
    ] {
        let res = env.get(path).await;
        assert_ne!(res.status, 404, "GET {path}: {}", res.trunc());
    }
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_CLIToolsStatusAPIKeyAliasUnchanged
#[tokio::test]
async fn cli_tools_status_api_key_alias_is_unchanged() {
    let env = Env::new();
    let res = env.get("/cli-tools/all-statuses").await;
    assert_ne!(res.status, 404, "alias disappeared: {}", res.trunc());
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_CORSPreflightOptionsRoutes
#[tokio::test]
async fn cors_preflight_options_routes() {
    let env = Env::new();
    for path in ["/health", "/api/health", "/api/tags", "/tags"] {
        let res = env.req(Method::OPTIONS, path).send().await;
        assert_eq!(res.status, 204, "OPTIONS {path}: {}", res.trunc());
        assert_eq!(res.header("access-control-allow-origin"), "*");
        assert!(
            res.header("access-control-allow-methods")
                .contains("OPTIONS")
        );
    }
    for path in ["/health", "/api/health"] {
        assert_eq!(
            env.get(path).await.header("access-control-allow-origin"),
            "*"
        );
    }
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_OptionsDoesNotBypassApiKeyElsewhere
#[tokio::test]
async fn options_does_not_bypass_api_key_elsewhere() {
    let env = Env::new();
    let res = env
        .req(Method::OPTIONS, "/chat/completions")
        .no_auth()
        .send()
        .await;
    assert!(
        matches!(res.status, 401 | 405),
        "unexpected status {}: {}",
        res.status,
        res.trunc()
    );
}

// go: internal/handlers/router_test.go::TestConsoleLogsRoutesUseDashboardSessionGate
#[tokio::test]
async fn console_logs_routes_use_dashboard_session_gate() {
    let env = Env::new();
    let path = "/api/translator/console-logs";
    let anonymous = env.req(Method::GET, path).no_auth().send().await;
    assert_eq!(anonymous.status, 401);
    assert!(!anonymous.error_message().is_empty());

    env.repo
        .create_api_key(busbar_db::repo::CreateApiKeyParams {
            id: "console-engine-key".into(),
            key: "test-api-key".into(),
            name: Some("test".into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("seed engine key");
    assert_eq!(
        env.req(Method::GET, path)
            .api_key("test-api-key")
            .send()
            .await
            .status,
        401
    );

    env.patch_settings(json!({"requireLogin":false}));
    assert_eq!(env.req(Method::GET, path).no_auth().send().await.status, 200);
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_CLIToolsStatusIsADashboardRead
#[tokio::test]
async fn cli_tools_status_is_a_dashboard_read() {
    let env = Env::new();
    let anon = env
        .req(Method::GET, "/api/cli-tools/all-statuses")
        .no_auth()
        .send()
        .await;
    assert_eq!(anon.status, 401);
    let token = busbar_auth::sign_session(
        &env.state.auth.jwt_secret,
        std::time::SystemTime::now(),
        busbar_auth::TOKEN_TTL,
        0,
        "",
    )
    .expect("session token");
    let authenticated = env
        .req(Method::GET, "/api/cli-tools/all-statuses")
        .header("cookie", &format!("{}={token}", busbar_auth::COOKIE_NAME))
        .no_auth()
        .send()
        .await;
    assert_eq!(authenticated.status, 200, "{}", authenticated.trunc());
    assert!(authenticated.text().contains("claude"));
}

// go: internal/integration/jailbreak_routes_test.go::TestJailbreakRoutesAreMounted
#[tokio::test]
async fn jailbreak_routes_are_mounted() {
    let env = Env::new();
    let cases = [
        (Method::GET, "/api/jailbreak"),
        (Method::PUT, "/api/jailbreak"),
        (Method::GET, "/api/jailbreak/presets"),
        (Method::PUT, "/api/jailbreak/presets"),
        (Method::GET, "/api/jailbreak/models"),
        (Method::PUT, "/api/jailbreak/models"),
        (Method::PUT, "/api/jailbreak/keys/model"),
        (Method::GET, "/api/jailbreak/keys/bindings"),
        (Method::GET, "/api/jailbreak/excludes"),
        (Method::PUT, "/api/jailbreak/excludes"),
        (Method::POST, "/api/jailbreak/import"),
        (Method::POST, "/api/jailbreak/resolve"),
        (Method::POST, "/api/jailbreak/preview"),
        (Method::POST, "/api/jailbreak/presets/upload"),
    ];
    for (method, path) in cases {
        let res = env.req(method.clone(), path).json(&json!({})).send().await;
        assert_ne!(
            res.status,
            404,
            "{method} {path} is not mounted: {}",
            res.trunc()
        );
    }
}
