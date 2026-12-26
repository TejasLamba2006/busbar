//! Batch of ported Go tests: chaos mode, console logs, router wiring, suggested models, rate-limit
//! chains.

use std::time::{Duration, SystemTime};

use axum::{
    body::Body,
    http::{Method, Request},
};
use http_body_util::BodyExt;
use nr_db::{repo::CreateApiKeyParams, usage::UsageHistoryWrite};
use serde_json::{Value, json};
use tower::ServiceExt;
use tracing_subscriber::prelude::*;

use crate::common::{Env, Reply, Upstream, chat_body};

/// An env whose dashboard answers without a login, as the Go handler tests call it directly.
fn open_env() -> Env {
    let env = Env::new();
    env.patch_settings(json!({"requireLogin": false, "requireApiKey": false}));
    env
}

fn session_cookie(env: &Env) -> String {
    let token = nr_auth::sign_session(
        &env.state.auth.jwt_secret,
        SystemTime::now(),
        nr_auth::TOKEN_TTL,
        0,
        "",
    )
    .expect("sign session token");
    format!("{}={token}", nr_auth::COOKIE_NAME)
}

// ---- chaos mode ----

async fn chaos_stub(env: &Env, status: u16, content: &str) -> Upstream {
    let content = content.to_owned();
    env.upstream(move |_| {
        if status == 200 {
            Reply::json(
                200,
                &json!({"choices":[{"message":{"role":"assistant","content":content}}]}).to_string(),
            )
        } else {
            Reply::json(status, r#"{"error":{"message":"upstream exploded"}}"#)
        }
    })
    .await
}

fn seed_chaos_connection(env: &Env, id: &str, provider: &str, name: &str, up: &Upstream, default_model: &str) {
    let mut data = serde_json::Map::new();
    data.insert("apiKey".into(), json!("sk-chaos-test"));
    data.insert("baseUrl".into(), json!(up.chat_url()));
    if !default_model.is_empty() {
        data.insert("defaultModel".into(), json!(default_model));
    }
    env.repo
        .create_provider_connection(id, provider, "apikey", name, Some(0), &data)
        .expect("seed connection");
}

async fn chaos_config(env: &Env) -> Value {
    let res = env.get("/api/chaos/config").await;
    res.assert_status(200);
    res.json()["config"].clone()
}

async fn enable_chaos(env: &Env) {
    env.put("/api/chaos/config", &json!({"enabled": true}))
        .await
        .assert_status(200);
}

async fn chaos_run(env: &Env, body: Value) -> Value {
    let res = env.post("/api/chaos/run", &body).await;
    assert_eq!(res.status, 200, "run = {}", res.trunc());
    res.json()
}

// go: internal/handlers/chaos_test.go::TestChaosConfigDefaults
#[tokio::test]
async fn chaos_config_defaults() {
    let env = open_env();
    let c = chaos_config(&env).await;
    assert_eq!(c["enabled"], false, "enabled = true, want default false");
    assert_eq!(c["defaultMode"], "parallel");
    assert!(
        c["providerOverrides"].as_array().is_none_or(|a| a.is_empty()),
        "providerOverrides = {}, want empty",
        c["providerOverrides"]
    );
    assert!(c["systemPrompt"].as_str().is_none_or(str::is_empty), "systemPrompt = {}", c["systemPrompt"]);
    assert_eq!(c["timeoutMs"], 120000);
    assert_eq!(c["maxTokens"], 4096);
}

// go: internal/handlers/chaos_test.go::TestChaosConfigPutRoundTrip
#[tokio::test]
async fn chaos_config_put_round_trips() {
    let env = open_env();
    env.put(
        "/api/chaos/config",
        &json!({
            "enabled": true,
            "defaultMode": "collaborative",
            "providerOverrides": [
                {"providerId": "deepseek", "modelId": "deepseek/deepseek-chat", "enabled": true},
                {"providerId": "mistral"},
            ],
            "systemPrompt": "compare the models",
            "timeoutMs": 600000,
            "maxTokens": 256,
        }),
    )
    .await
    .assert_status(200);
    // The second override omits enabled: an absent flag never disables a provider.
    let c = chaos_config(&env).await;
    assert!(
        c["enabled"] == true
            && c["defaultMode"] == "collaborative"
            && c["systemPrompt"] == "compare the models"
            && c["timeoutMs"] == 600000
            && c["maxTokens"] == 256,
        "config did not round-trip: {c}"
    );
    let overrides = c["providerOverrides"].as_array().expect("overrides");
    assert!(
        overrides.len() == 2 && overrides[1]["enabled"] == true,
        "override enabled default: {overrides:?}"
    );
    // Persisted in the settings kv under the OmniRoute key.
    let raw = env.repo.get_settings_raw().expect("settings raw");
    assert!(raw.contains_key("chaosModeConfig"), "chaosModeConfig missing from settings kv: {raw:?}");
}

// go: internal/handlers/chaos_test.go::TestChaosConfigPutValidatesBounds
#[tokio::test]
async fn chaos_config_put_validates_bounds() {
    let env = open_env();
    let too_many: Vec<Value> = (0..201).map(|i| json!({"providerId": format!("p{i}")})).collect();
    let cases: Vec<(&str, Value)> = vec![
        ("timeout below min", json!({"timeoutMs": 4999})),
        ("timeout above max", json!({"timeoutMs": 600001})),
        ("maxTokens below min", json!({"maxTokens": 255})),
        ("maxTokens above max", json!({"maxTokens": 128001})),
        ("bad mode", json!({"defaultMode": "sequential"})),
        ("systemPrompt too long", json!({"systemPrompt": "x".repeat(10001)})),
        ("too many overrides", json!({"providerOverrides": too_many})),
        ("override without providerId", json!({"providerOverrides": [{"modelId": "m"}]})),
    ];
    for (name, config) in cases {
        let res = env.put("/api/chaos/config", &config).await;
        assert_eq!(res.status, 400, "{name}: PUT invalid config = {}, want 400, body: {}", res.status, res.trunc());
    }
    // A refused write must not persist anything.
    let stored = env.get("/api/chaos/config").await;
    assert!(
        !stored.text().contains(r#""enabled":true"#),
        "a refused PUT changed the stored config: {}",
        stored.text()
    );
}

// go: internal/handlers/chaos_test.go::TestChaosConfigDeleteResets
#[tokio::test]
async fn chaos_config_delete_resets() {
    let env = open_env();
    env.put("/api/chaos/config", &json!({"enabled": true, "timeoutMs": 30000}))
        .await
        .assert_status(200);
    env.delete("/api/chaos/config").await.assert_status(200);
    let text = env.get("/api/chaos/config").await.text();
    assert!(
        !text.contains(r#""timeoutMs":30000"#) && !text.contains(r#""enabled":true"#),
        "DELETE did not reset to defaults: {text}"
    );
}

// go: internal/handlers/chaos_test.go::TestChaosRunNotEnabled
#[tokio::test]
async fn chaos_run_not_enabled() {
    let env = open_env();
    let up = chaos_stub(&env, 200, "hi").await;
    seed_chaos_connection(&env, "conn-a", "deepseek", "DeepSeek", &up, "deepseek/deepseek-chat");
    let res = env.post("/api/chaos/run", &json!({"task": "say hi"})).await;
    assert_eq!(res.status, 400, "run with chaos disabled = {}, want 400", res.status);
    assert!(res.text().contains("Chaos Mode is not enabled"), "unexpected error body: {}", res.text());
}

// go: internal/handlers/chaos_test.go::TestChaosRunRequiresTask
#[tokio::test]
async fn chaos_run_requires_task() {
    let env = open_env();
    let up = chaos_stub(&env, 200, "hi").await;
    seed_chaos_connection(&env, "conn-a", "deepseek", "DeepSeek", &up, "deepseek/deepseek-chat");
    enable_chaos(&env).await;
    let empty = env.post("/api/chaos/run", &json!({"task": ""})).await;
    assert_eq!(empty.status, 400, "empty task = {}, want 400", empty.status);
    let oversized = env.post("/api/chaos/run", &json!({"task": "x".repeat(100001)})).await;
    assert_eq!(oversized.status, 400, "oversized task = {}, want 400", oversized.status);
}

// go: internal/handlers/chaos_test.go::TestChaosRunParallel
#[tokio::test]
async fn chaos_run_parallel() {
    let env = open_env();
    let stub_a = chaos_stub(&env, 200, "answer from deepseek").await;
    let stub_b = chaos_stub(&env, 200, "answer from mistral").await;
    seed_chaos_connection(&env, "conn-a", "deepseek", "DeepSeek", &stub_a, "deepseek/deepseek-chat");
    seed_chaos_connection(&env, "conn-b", "mistral", "Mistral", &stub_b, "mistral/mistral-large");
    enable_chaos(&env).await;
    let resp = chaos_run(&env, json!({"task": "say hi"})).await;
    assert_eq!(resp["mode"], "parallel");
    assert_eq!(resp["task"], "say hi");
    assert_eq!(resp["totalProviders"], 2);
    assert_eq!(resp["totalResults"], 2);
    assert!(resp["startedAt"].as_str().is_some_and(|s| !s.is_empty()), "startedAt missing: {}", resp["startedAt"]);
    let models = resp["models"].as_array().expect("models");
    assert_eq!(models.len(), 2, "models = {models:?}, want 2 entries");
    let mut statuses = std::collections::BTreeSet::new();
    for entry in models {
        let status = entry["status"].as_str().unwrap_or_default().to_owned();
        assert_eq!(status, "success", "status = {status}, want success (entry: {entry})");
        assert!(!entry["durationMs"].is_null(), "durationMs missing: {entry}");
        statuses.insert(status);
    }
    assert_eq!(statuses.len(), 1, "statuses = {statuses:?}, want only success");
    // Each provider's own upstream saw exactly one request, with the OmniRoute dispatch shape:
    // system+user messages, stream off, max_tokens 4096.
    for (name, stub) in [("deepseek", &stub_a), ("mistral", &stub_b)] {
        let reqs = stub.requests();
        assert_eq!(reqs.len(), 1, "{name} upstream got {} requests, want 1", reqs.len());
        let sent = reqs[0].json();
        assert!(
            sent["model"].as_str().unwrap_or_default().contains(name),
            "{name} upstream got model {}",
            sent["model"]
        );
        assert!(
            sent["stream"] != true && sent["max_tokens"] == 4096,
            "{name} upstream got stream={} max_tokens={}, want stream=false max_tokens=4096",
            sent["stream"],
            sent["max_tokens"]
        );
        let messages = sent["messages"].as_array().expect("messages");
        assert!(
            messages.len() == 2
                && messages[0]["role"] == "system"
                && messages[1]["role"] == "user"
                && messages[1]["content"] == "say hi",
            "{name} upstream messages: {messages:?}"
        );
    }
}

// go: internal/handlers/chaos_test.go::TestChaosRunCollaborativeChainsContext
#[tokio::test]
async fn chaos_run_collaborative_chains_context() {
    let env = open_env();
    let stub_a = chaos_stub(&env, 200, "first answer").await;
    let stub_b = chaos_stub(&env, 200, "second answer").await;
    seed_chaos_connection(&env, "conn-a", "deepseek", "DeepSeek", &stub_a, "deepseek/deepseek-chat");
    seed_chaos_connection(&env, "conn-b", "mistral", "Mistral", &stub_b, "mistral/mistral-large");
    enable_chaos(&env).await;
    let resp = chaos_run(&env, json!({"task": "design a cache key", "mode": "collaborative"})).await;
    assert_eq!(resp["models"].as_array().map(Vec::len), Some(2), "models = {}", resp["models"]);
    // The second participant builds on the first answer.
    let second = stub_b.requests();
    assert_eq!(second.len(), 1, "mistral got {} requests", second.len());
    let sent = second[0].text();
    assert!(
        sent.contains("Previous model's output") && sent.contains("first answer"),
        "collaborative context did not reach the second upstream: {sent}"
    );
    // Collaborative runs carry a summary joining the successful answers.
    let summary = resp["summary"].as_str().unwrap_or_default();
    assert!(
        summary.contains("first answer") && summary.contains("second answer"),
        "summary = {summary:?}, want both answers"
    );
    // Parallel runs carry no summary.
    let parallel = chaos_run(&env, json!({"task": "design a cache key"})).await;
    assert!(parallel.get("summary").is_none(), "parallel run carried a summary: {}", parallel["summary"]);
}

// go: internal/handlers/chaos_test.go::TestChaosRunOneProviderFailsRunContinues
#[tokio::test]
async fn chaos_run_one_provider_fails_run_continues() {
    let env = open_env();
    let bad = chaos_stub(&env, 500, "").await;
    let good = chaos_stub(&env, 200, "fine here").await;
    seed_chaos_connection(&env, "conn-a", "deepseek", "DeepSeek", &bad, "deepseek/deepseek-chat");
    seed_chaos_connection(&env, "conn-b", "mistral", "Mistral", &good, "mistral/mistral-large");
    enable_chaos(&env).await;
    let resp = chaos_run(&env, json!({"task": "say hi"})).await;
    let models = resp["models"].as_array().expect("models");
    assert_eq!(models.len(), 2, "models = {models:?}");
    let (mut saw_error, mut saw_success) = (false, false);
    for entry in models {
        match entry["status"].as_str() {
            Some("error") => {
                saw_error = true;
                let message = entry["error"].as_str().unwrap_or_default();
                assert!(message.starts_with("API 500:"), "error = {message:?}, want API 500 prefix");
                assert!(entry["content"].is_null(), "error result carried content: {entry}");
            }
            Some("success") => saw_success = true,
            _ => {}
        }
    }
    assert!(saw_error && saw_success, "statuses incomplete: error={saw_error} success={saw_success} ({models:?})");
}

// go: internal/handlers/chaos_test.go::TestChaosRunDisabledOverrideSkipped
#[tokio::test]
async fn chaos_run_disabled_override_skipped() {
    let env = open_env();
    let stub_a = chaos_stub(&env, 200, "answer from deepseek").await;
    let stub_b = chaos_stub(&env, 200, "answer from mistral").await;
    seed_chaos_connection(&env, "conn-a", "deepseek", "DeepSeek", &stub_a, "deepseek/deepseek-chat");
    seed_chaos_connection(&env, "conn-b", "mistral", "Mistral", &stub_b, "mistral/mistral-large");
    env.put(
        "/api/chaos/config",
        &json!({"enabled": true, "providerOverrides": [{"providerId": "mistral", "enabled": false}]}),
    )
    .await
    .assert_status(200);
    // Explicitly requested but disabled by config: reported skipped, not run.
    let resp = chaos_run(&env, json!({"task": "say hi", "providers": ["mistral"]})).await;
    let models = resp["models"].as_array().expect("models");
    assert_eq!(models.len(), 1, "models = {models:?}, want one skipped entry");
    assert_eq!(models[0]["status"], "skipped", "status = {}, want skipped", models[0]["status"]);
    assert_eq!(stub_b.count(), 0, "disabled provider was dispatched upstream");
    // A provider filter naming nothing active is a 400.
    let res = env.post("/api/chaos/run", &json!({"task": "say hi", "providers": ["nope"]})).await;
    assert!(
        res.status == 400 && res.text().contains("None of the specified providers are active"),
        "unknown provider filter = {} {}",
        res.status,
        res.text()
    );
}

// go: internal/handlers/chaos_test.go::TestChaosRunOverrideModelWins
#[tokio::test]
async fn chaos_run_override_model_wins() {
    let env = open_env();
    let stub_a = chaos_stub(&env, 200, "answer").await;
    seed_chaos_connection(&env, "conn-a", "deepseek", "DeepSeek", &stub_a, "deepseek/deepseek-chat");
    env.put(
        "/api/chaos/config",
        &json!({
            "enabled": true,
            "providerOverrides": [{"providerId": "deepseek", "modelId": "deepseek/deepseek-reasoner"}],
        }),
    )
    .await
    .assert_status(200);
    chaos_run(&env, json!({"task": "say hi"})).await;
    let reqs = stub_a.requests();
    assert_eq!(reqs.len(), 1, "upstream got {} requests", reqs.len());
    // The gateway sends the provider-stripped model on the wire; the override reached the
    // upstream because the default (deepseek-chat) would read differently.
    assert_eq!(reqs[0].model(), "deepseek-reasoner", "model must be the override's deepseek-reasoner");
}

// go: internal/handlers/chaos_test.go::TestChaosRunSelectionErrors
#[tokio::test]
async fn chaos_run_selection_errors() {
    let env = open_env();
    let stub = chaos_stub(&env, 200, "answer").await;
    // No connections at all.
    enable_chaos(&env).await;
    let res = env.post("/api/chaos/run", &json!({"task": "say hi"})).await;
    assert!(
        res.status == 400 && res.text().contains("No active provider connections found"),
        "no connections = {} {}",
        res.status,
        res.text()
    );
    // Connections exist but neither carries a default model.
    seed_chaos_connection(&env, "conn-a", "deepseek", "DeepSeek", &stub, "");
    let res = env.post("/api/chaos/run", &json!({"task": "say hi"})).await;
    assert!(
        res.status == 400 && res.text().contains("No provider has a model set"),
        "no model anywhere = {} {}",
        res.status,
        res.text()
    );
}

// ---- console logs ----

/// The console buffer and level are process-wide: one test at a time owns them.
static CONSOLE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn console_guard() -> tokio::sync::MutexGuard<'static, ()> {
    CONSOLE.lock().await
}

/// Emits through the same layer the binary installs, on this thread only.
fn emit(env: &Env, emit: impl FnOnce()) {
    let subscriber = tracing_subscriber::registry().with(env.state.console_log.layer());
    tracing::subscriber::with_default(subscriber, emit);
}

// go: internal/handlers/consolelog_file_test.go::TestConsoleLogsExportDownloadsTheBuffer
#[tokio::test]
async fn console_logs_export_downloads_the_buffer() {
    let _guard = console_guard().await;
    let env = open_env();
    env.state.console_log.clear();
    emit(&env, || {
        tracing::info!(tag = "export", "first exported line");
        tracing::info!(tag = "export", "second exported line");
    });
    let res = env.get("/api/translator/console-logs/export").await;
    assert_eq!(res.status, 200, "export expected 200, got {}: {}", res.status, res.trunc());
    let disposition = res.header("content-disposition");
    assert!(
        disposition.starts_with(r#"attachment; filename="9router-console-logs-"#),
        "export must be an attachment, got {disposition:?}"
    );
    let got = res.json();
    assert_eq!(got["success"], true, "export body missing success: {got}");
    assert_eq!(got["count"], 2, "export carried {} entries, want 2", got["logs"]);
    assert_eq!(got["logs"].as_array().map(Vec::len), Some(2));
    env.state.console_log.clear();
}

// The tail tests live beside `tail_file` in nr-api (console_log.rs): the log path is a parameter
// there, so no test touches the process environment.

// go: internal/handlers/consolelog_level_test.go::TestConsoleLogsLevelGetPut
#[tokio::test]
async fn console_logs_level_get_put() {
    let _guard = console_guard().await;
    let env = open_env();
    let previous = env.state.console_log.level();
    let res = env.get("/api/translator/console-logs/level").await;
    assert_eq!(res.status, 200, "GET level expected 200, got {}", res.status);
    let got = res.json();
    assert!(
        got["success"] == true && got["level"] == env.state.console_log.level(),
        "unexpected GET body: {got}"
    );

    for level in ["debug", "warn", "error", "info"] {
        let res = env.put("/api/translator/console-logs/level", &json!({"level": level})).await;
        assert_eq!(res.status, 200, "PUT level={level} expected 200, got {}: {}", res.status, res.trunc());
        let out = res.json();
        assert!(
            out["level"] == level && env.state.console_log.level() == level,
            "level not applied: body={out} current={}",
            env.state.console_log.level()
        );
    }

    // Invalid level must be rejected without changing the current level.
    let res = env.put("/api/translator/console-logs/level", &json!({"level": "verbose"})).await;
    assert_eq!(res.status, 400, "PUT invalid level expected 400, got {}", res.status);
    assert_eq!(env.state.console_log.level(), "info", "invalid PUT changed the level");
    env.state.console_log.set_level(previous);
}

/// Drives the console log stream just far enough to read the buffered init batch (the first SSE
/// frame) and returns the `line` of every entry in it.
async fn collect_init(env: &Env, target: &str) -> Vec<String> {
    let router = nr_server::build_router(env.state.clone());
    let response = router
        .oneshot(Request::get(target).body(Body::empty()).unwrap())
        .await
        .expect("stream response");
    assert_eq!(response.status().as_u16(), 200, "stream status, want 200");
    let mut body = response.into_body();
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("an init frame within 5s")
        .expect("a frame")
        .expect("frame without error");
    let data = frame.into_data().expect("a data frame");
    let text = String::from_utf8_lossy(&data).into_owned();
    let start = text.find("data: ").unwrap_or_else(|| panic!("no SSE data frame in {text:?}")) + "data: ".len();
    let payload = text[start..].split("\n\n").next().unwrap();
    let init: Value = serde_json::from_str(payload).unwrap_or_else(|e| panic!("unmarshal init frame {payload:?}: {e}"));
    assert_eq!(init["type"], "init", "first frame type, want init");
    init["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["line"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn emit_switches(env: &Env, providers: &[&str]) {
    emit(env, || {
        for provider in providers {
            match *provider {
                "openai" => tracing::info!(tag = "fallback", provider = "openai", "switching account"),
                "deepseek" => tracing::info!(tag = "fallback", provider = "deepseek", "switching account"),
                "opencode-zen" => tracing::info!(tag = "fallback", provider = "opencode-zen", "switching account"),
                other => unreachable!("{other}"),
            }
        }
    });
}

// go: internal/handlers/consolelog_provider_filter_test.go::TestHandleConsoleLogsStreamUnfilteredByDefault
#[tokio::test]
async fn console_logs_stream_unfiltered_by_default() {
    let _guard = console_guard().await;
    let env = open_env();
    env.state.console_log.clear();
    emit_switches(&env, &["openai", "deepseek"]);
    let entries = collect_init(&env, "/api/translator/console-logs/stream").await;
    env.state.console_log.clear();
    assert_eq!(entries.len(), 2, "unfiltered stream entries, want 2: {entries:?}");
}

// go: internal/handlers/consolelog_provider_filter_test.go::TestHandleConsoleLogsStreamProviderFilter
#[tokio::test]
async fn console_logs_stream_provider_filter() {
    let _guard = console_guard().await;
    let env = open_env();
    env.state.console_log.clear();
    emit_switches(&env, &["openai", "deepseek", "opencode-zen"]);
    let entries = collect_init(&env, "/api/translator/console-logs/stream?provider=openai").await;
    assert_eq!(entries.len(), 1, "filtered entries, want 1: {entries:?}");
    assert!(entries[0].contains("provider=openai"), "kept entry does not name the provider: {:?}", entries[0]);
    assert!(!entries[0].contains("deepseek"), "other provider leaked through: {:?}", entries[0]);

    // A prefix must not match a longer provider name.
    let zen = collect_init(&env, "/api/translator/console-logs/stream?provider=opencode-zen").await;
    env.state.console_log.clear();
    assert!(
        zen.len() == 1 && zen[0].contains("provider=opencode-zen"),
        "provider-prefix filter matched wrong entries: {zen:?}"
    );
}

// ---- router wiring ----

// go: internal/handlers/jailbreak_prod_routes_test.go::TestSetupServerRouter_JailbreakRoutesAreLive
#[tokio::test]
async fn jailbreak_routes_are_live_on_the_production_router() {
    let env = Env::new();
    let cookie = session_cookie(&env);
    for (method, path) in [
        (Method::GET, "/api/jailbreak"),
        (Method::PUT, "/api/jailbreak"),
        (Method::GET, "/api/jailbreak/presets"),
        (Method::PUT, "/api/jailbreak/presets"),
        (Method::GET, "/api/jailbreak/models"),
        (Method::PUT, "/api/jailbreak/models"),
        (Method::GET, "/api/jailbreak/excludes"),
        (Method::PUT, "/api/jailbreak/excludes"),
        (Method::POST, "/api/jailbreak/import"),
        (Method::POST, "/api/jailbreak/presets/upload"),
    ] {
        let res = env.req(method.clone(), path).no_auth().header("cookie", &cookie).send().await;
        assert_ne!(res.status, 404, "{method} {path} is not registered on the production router: {}", res.text());
        assert!(
            !res.text().contains("404 page not found"),
            "{method} {path} fell through to the not-found handler"
        );
    }
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_SPARoutes
#[tokio::test]
async fn spa_routes() {
    let env = Env::new();
    // Unauthenticated with login required, /dashboard pages redirect to /login while the other SPA
    // aliases still serve the shell (the SPA shows the login screen itself).
    for path in [
        "/dashboard",
        "/dashboard/combos",
        "/dashboard/providers",
        "/dashboard/terminal",
        "/dashboard/usage",
        "/dashboard/quota",
    ] {
        let res = env.req(Method::GET, path).no_auth().send().await;
        assert_eq!(res.status, 302, "expected GET {path} to redirect to /login, got {}", res.status);
        assert_eq!(res.header("location"), "/login", "GET {path} Location");
    }
    for path in [
        "/login",
        "/connections",
        "/combos",
        "/analytics",
        "/terminal",
        "/keys",
        "/settings",
        "/providers",
        "/usage",
        "/quota",
    ] {
        let res = env.req(Method::GET, path).no_auth().send().await;
        assert_eq!(
            res.status,
            200,
            "expected GET {path} to return 200, got {} (Location: {}): {}",
            res.status,
            res.header("location"),
            res.trunc()
        );
    }
    // Static assets work.
    let asset = env.req(Method::GET, "/providers/anthropic.png").no_auth().send().await;
    assert_eq!(asset.status, 200, "expected GET /providers/anthropic.png to return 200, got {}", asset.status);
    // PWA shell files referenced by index.html are served at the root.
    for path in ["/sw.js", "/manifest.webmanifest", "/manifest.json"] {
        let res = env.req(Method::GET, path).no_auth().send().await;
        assert_eq!(res.status, 200, "expected GET {path} to return 200, got {}", res.status);
    }
    // Non-existent static assets return 404.
    let missing = env.req(Method::GET, "/assets/missing.js").no_auth().send().await;
    assert_eq!(missing.status, 404, "expected GET /assets/missing.js to return 404, got {}", missing.status);
    // API endpoints like /api/settings are not shadowed by the SPA handler.
    let api = env.req(Method::GET, "/api/settings").no_auth().send().await;
    assert_ne!(api.status, 404, "expected /api/settings to be handled by the API handler, not 404");
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_ModelTestDashboardSession
#[tokio::test]
async fn model_test_accepts_a_dashboard_session() {
    let env = Env::new();
    let body = json!({"model": "openai/gpt-4"});
    // requireLogin defaults to on.
    let anon = env.req(Method::POST, "/api/models/test").no_auth().json(&body).send().await;
    assert_eq!(anon.status, 401, "anonymous /api/models/test status, want 401");
    let session = env
        .req(Method::POST, "/api/models/test")
        .no_auth()
        .header("cookie", &session_cookie(&env))
        .json(&body)
        .send()
        .await;
    assert_eq!(
        session.status, 200,
        "session-authenticated /api/models/test status, want 200 (ping outcome, not auth 401): {}",
        session.trunc()
    );
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_CodexResetCreditsAreLive
#[tokio::test]
async fn codex_reset_credits_are_live_on_the_production_router() {
    let env = Env::new();
    // No access token: the handler refuses with 401 before any upstream call, so the test never
    // reaches chatgpt.com. A non-404 still proves the route reached the handler.
    let data = json!({"providerSpecificData": {"chatgptAccountId": "acct-1"}});
    env.repo
        .create_provider_connection("codex-1", "codex", "oauth", "Codex", Some(1), data.as_object().unwrap())
        .expect("seed connection");
    let cookie = session_cookie(&env);
    for (method, path) in [
        (Method::GET, "/api/usage/codex-1/reset-credits"),
        (Method::POST, "/api/usage/codex-1/reset-credits/consume"),
    ] {
        // Anything that is not a 404 proves the route reached the handler.
        let res = env.req(method.clone(), path).no_auth().header("cookie", &cookie).send().await;
        assert_ne!(res.status, 404, "{method} {path} is not registered on the production router: {}", res.text());
        assert!(!res.text().contains("404 page not found"), "{method} {path} fell through to the not-found handler");
    }
    // Anonymous callers must still be stopped by the dashboard gate.
    let anon = env
        .req(Method::GET, "/api/usage/codex-1/reset-credits")
        .no_auth()
        .send()
        .await;
    assert_eq!(anon.status, 401, "anonymous status, want 401");
}

// ---- rate limits through the real chain ----

async fn v1_chat(env: &Env, key: &str) -> crate::common::Res {
    env.req(Method::POST, "/v1/chat/completions")
        .api_key(key)
        .json(&chat_body("deepseek/deepseek-chat", false))
        .send()
        .await
}

fn new_key(env: &Env, id: &str, raw: &str, name: &str) {
    env.repo
        .create_api_key(CreateApiKeyParams {
            id: id.into(),
            key: raw.into(),
            name: Some(name.into()),
            machine_id: Some("m".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("create key");
}

// go: internal/handlers/ratelimit_fullstack_test.go::TestFullStackQuotaRefusesRealBearerKey
#[tokio::test]
async fn full_stack_quota_refuses_a_real_bearer_key() {
    let (env, _up) = Env::provider().await;
    let raw = "sk-fullstack-abcdefghijklmnop";
    new_key(&env, "full1", raw, "full stack");
    env.repo.set_api_key_budget("full1", 1000, 0).expect("budget");

    // Under budget.
    let ok = v1_chat(&env, raw).await;
    assert_eq!(ok.status, 200, "under-budget status, want 200: {}", ok.trunc());

    // Spend past the quota, under the masked form the gateway writes.
    let masked = format!("{}***{}", &raw[..8], &raw[raw.len() - 4..]);
    env.repo
        .insert_usage_history(&UsageHistoryWrite {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            connection_id: "c1".into(),
            api_key: masked,
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 800,
            completion_tokens: 300,
            status: "success".into(),
            tokens: "{}".into(),
            meta: "{}".into(),
            ..UsageHistoryWrite::default()
        })
        .expect("insert usage");

    let refused = v1_chat(&env, raw).await;
    assert_eq!(refused.status, 429, "over-budget status, want 429: {}", refused.trunc());
    assert_eq!(refused.header("x-token-quota-limit"), "1000", "X-Token-Quota-Limit");
}

// go: internal/handlers/ratelimit_fullstack_test.go::TestFullStackRejectsBadKey
#[tokio::test]
async fn full_stack_rejects_a_bad_key() {
    let (env, up) = Env::provider().await;
    let res = v1_chat(&env, "sk-does-not-exist-000000").await;
    assert_eq!(res.status, 401, "status, want 401");
    assert_eq!(up.count(), 0, "an unknown key reached the provider");
}

// go: internal/handlers/ratelimit_fullstack_test.go::TestFullStackRPMLimitEnforced
#[tokio::test]
async fn full_stack_rpm_limit_is_enforced() {
    let (env, _up) = Env::provider().await;
    let raw = "sk-rpm-fullstack-abcdefghij";
    new_key(&env, "rpm1", raw, "rpm");
    env.repo.set_api_key_rate_windows("rpm1", 1, 0, 0, 0, 0).expect("rate limit");
    assert_eq!(v1_chat(&env, raw).await.status, 200, "first request, want 200");
    assert_eq!(v1_chat(&env, raw).await.status, 429, "second request, want 429");
}

// ---- suggested models ----

async fn suggested(env: &Env, feed_body: &'static str, kind: &str) -> (Value, Upstream) {
    let feed = env.upstream(move |_| Reply::json(200, feed_body)).await;
    let target = format!(
        "/api/providers/suggested-models?url={}&type={kind}",
        urlencoding::encode(&feed.url)
    );
    let res = env.get(&target).await;
    assert_eq!(res.status, 200, "expected 200, got {}: {}", res.status, res.trunc());
    (res.json()["data"].clone(), feed)
}

fn ids(data: &Value) -> Vec<String> {
    data.as_array()
        .expect("data array")
        .iter()
        .map(|m| m["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

// go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsVercelFree
#[tokio::test]
async fn suggested_models_vercel_free() {
    let env = open_env();
    // The real /v1/models shape: price keys input/output, window context_window; the four
    // baseten/convai rows are zero-priced at 8k-16k context, exactly what the 200k floor excludes.
    let (data, _) = suggested(
        &env,
        r#"{"object":"list","data":[
            {"id":"nvidia/nemotron-3.5-lightning-free","name":"Nemotron 3.5 Lightning","context_window":1000000,"pricing":{"input":"0","output":"0"}},
            {"id":"poolside/laguna-s-2.1-free","name":"Laguna S 2.1","context_window":256000,"pricing":{"input":"0","output":"0"}},
            {"id":"reflection/beam","name":"Beam 1.0","context_window":1048576,"pricing":{"input":"0","output":"0"}},
            {"id":"stealth/glyph-cluster","name":"Glyph Cluster","context_window":256000,"pricing":{"input":"0","output":"0"}},
            {"id":"baseten/elephant-1","name":"Elephant 1","context_window":16384,"pricing":{"input":"0","output":"0"}},
            {"id":"convaiinnovations/laya","name":"Laya","context_window":8192,"pricing":{"input":"0","output":"0"}},
            {"id":"openai/gpt-5.5","name":"GPT-5.5","context_window":400000,"pricing":{"input":"0.0000012","output":"0.0000096"}},
            {"id":"anthropic/claude-sonnet-5","name":"Claude Sonnet 5","context_window":1000000,"pricing":{"input":"0.000003","output":"0.000015"}}
        ]}"#,
        "vercel-free",
    )
    .await;
    assert_eq!(
        ids(&data),
        [
            "nvidia/nemotron-3.5-lightning-free",
            "poolside/laguna-s-2.1-free",
            "reflection/beam",
            "stealth/glyph-cluster",
        ]
    );
    // The window is read from context_window, not context_length: beam is the widest row.
    assert_eq!(data[2]["contextLength"], 1048576, "expected beam contextLength 1048576");
}

// go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsCommandCodeFree
#[tokio::test]
async fn suggested_models_command_code_free() {
    let env = open_env();
    // No pricing block: the ":free"/"-free" id suffix is the only signal.
    let (data, _) = suggested(
        &env,
        r#"{"object":"list","data":[
            {"id":"reflection/beam:free","name":"Beam 1.0","context_length":1048576,"supported_endpoints":["/chat/completions"]},
            {"id":"stealth/glyph-cluster:free","name":"Glyph Cluster","context_length":262144},
            {"id":"poolside/laguna-s-2.1-free","name":"Laguna S 2.1","context_length":262144},
            {"id":"minimax/minimax-m3.1-flash","name":"MiniMax M3.1 Flash","context_length":1000000},
            {"id":"MiniMaxAI/MiniMax-M3","name":"MiniMax M3","context_length":1000000},
            {"id":"claude-sonnet-5-5","name":"Claude Sonnet 5.5","context_length":1000000}
        ]}"#,
        "commandcode-free",
    )
    .await;
    assert_eq!(
        ids(&data),
        ["poolside/laguna-s-2.1-free", "reflection/beam:free", "stealth/glyph-cluster:free"]
    );
    // Sorted by id, so the second row carries beam's context window.
    assert_eq!(data[1]["contextLength"], 1048576, "expected beam contextLength 1048576");
}

// go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsOpencodeFree
#[tokio::test]
async fn suggested_models_opencode_free() {
    let env = open_env();
    let (data, _) = suggested(
        &env,
        r#"{"data":[
            {"id":"muse-spark-free"},
            {"id":"big-pickle"},
            {"id":"deepseek-v4-flash-free"},
            {"id":"gpt-paid"}
        ]}"#,
        "opencode-free",
    )
    .await;
    let found = ids(&data);
    assert!(
        found.contains(&"muse-spark-free".to_owned()) && found.contains(&"big-pickle".to_owned()),
        "expected free models, got {data}"
    );
    assert!(
        !found.contains(&"deepseek-v4-flash-free".to_owned()) && !found.contains(&"gpt-paid".to_owned()),
        "dead/paid models should be filtered, got {data}"
    );
}

// go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsOpenRouterFree
#[tokio::test]
async fn suggested_models_open_router_free() {
    let env = open_env();
    let (data, _) = suggested(
        &env,
        r#"{"data":[
            {"id":"a-free","name":"A","pricing":{"prompt":"0","completion":"0"},"context_length":250000},
            {"id":"b-paid","name":"B","pricing":{"prompt":"0.01","completion":"0"},"context_length":300000},
            {"id":"c-short","name":"C","pricing":{"prompt":"0","completion":"0"},"context_length":32000}
        ]}"#,
        "openrouter-free",
    )
    .await;
    assert_eq!(ids(&data), ["a-free"], "expected only a-free, got {data}");
    assert_eq!(data[0]["contextLength"], 250000, "expected contextLength 250000, got {}", data[0]);
}

// go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsBadRequests
#[tokio::test]
async fn suggested_models_bad_requests() {
    let env = open_env();
    for target in [
        "/api/providers/suggested-models",
        "/api/providers/suggested-models?url=http://x&type=nope",
    ] {
        let res = env.get(target).await;
        assert_eq!(res.status, 400, "{target}: expected 400, got {}", res.status);
    }
    // Unreachable feed: 200 with empty data (upstream parity).
    let res = env
        .get("/api/providers/suggested-models?url=http://127.0.0.1:1/nope&type=mimo-free")
        .await;
    assert_eq!(res.status, 200, "unreachable feed: expected 200, got {}", res.status);
    let out = res.json();
    assert!(
        out["data"].as_array().is_some_and(Vec::is_empty),
        "expected empty data, got {}",
        out["data"]
    );
}

// go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsNousFree
#[tokio::test]
async fn suggested_models_nous_free() {
    let env = open_env();
    let (data, feed) = suggested(
        &env,
        r#"{"data":[
            {"id":"vendor/free-chat","name":"Free Chat","context_length":262144,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["text"]}},
            {"id":"vendor/paid-chat","context_length":262144,"pricing":{"prompt":"0.01","completion":"0"},"architecture":{"output_modalities":["text"]}},
            {"id":"vendor/short-chat","context_length":131072,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["text"]}},
            {"id":"vendor/embedding","context_length":262144,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["embeddings"]}}
        ]}"#,
        "nous-free",
    )
    .await;
    assert_eq!(ids(&data), ["vendor/free-chat"], "expected only vendor/free-chat, got {data}");
    assert_eq!(data[0]["contextLength"], 262144, "expected contextLength 262144, got {}", data[0]);
    // Nous's catalogue is behind Cloudflare, which refuses a library identity with 403.
    assert_eq!(
        feed.last().header("user-agent"),
        nr_policy::constants::DEFAULT_CLIENT_USER_AGENT,
        "feed User-Agent"
    );
}
