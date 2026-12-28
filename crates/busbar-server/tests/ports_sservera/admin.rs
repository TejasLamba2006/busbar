//! Dashboard-side routes: playground chat, auto-ping schedule settings, storage maintenance.
use std::time::SystemTime;

use axum::http::Method;
use serde_json::{Value, json};

use crate::common::*;
use crate::util::*;

fn playground_body(extra: Value) -> Value {
    let mut body = json!({
        "model": "deepseek/deepseek-chat",
        "stream": false,
        "messages": [{"role": "user", "content": "Summarize the Go memory model."}],
    });
    body.as_object_mut()
        .expect("body")
        .extend(extra.as_object().cloned().unwrap_or_default());
    body
}

// go: internal/integration/playground_test.go::TestPlaygroundChatForwardsThroughEngine
#[tokio::test]
async fn playground_chat_forwards_through_engine() {
    let (env, up) = Env::provider().await;
    let res = env.post("/api/playground/chat", &playground_body(json!({}))).await;
    res.assert_status(200);
    let completion = res.json();
    let choices = completion["choices"].as_array().cloned().unwrap_or_default();
    assert!(
        choices.len() == 1 && choices[0]["message"]["content"] == "upstream reply",
        "playground reply = {completion}, want the upstream content"
    );
    let sent = up.last();
    assert_eq!(sent.model(), "deepseek-chat");
    assert_eq!(sent.header("authorization"), "Bearer sk-upstream", "want the connection credential");
}

// go: internal/integration/playground_test.go::TestPlaygroundChatAttributesUsageToKey
#[tokio::test]
async fn playground_chat_attributes_usage_to_key() {
    let (env, up) = Env::provider().await;
    env.post("/api/playground/chat", &playground_body(json!({"keyId": "integration-key"})))
        .await
        .assert_status(200);
    assert_eq!(up.count(), 1, "upstream requests");
    env.flush_usage().await;
    let client_key: String = sql_scalar(
        &env,
        "SELECT COALESCE(clientKey, '') FROM usageHistory WHERE id = (SELECT MAX(id) FROM usageHistory)",
    );
    assert!(!client_key.is_empty(), "usage row clientKey is empty, want the picked key's mask");
}

// go: internal/integration/playground_test.go::TestPlaygroundChatEnforcesKeyAllowlist
#[tokio::test]
async fn playground_chat_enforces_key_allowlist() {
    let (env, _up) = Env::provider().await;
    env.put("/api/keys/integration-key/models", &json!({"models": ["openai/gpt-5-mini"]}))
        .await
        .assert_status(200);
    let res = env
        .post("/api/playground/chat", &playground_body(json!({"keyId": "integration-key"})))
        .await;
    assert_eq!(res.status, 403, "denied model: {}", res.trunc());
}

// go: internal/integration/playground_test.go::TestPlaygroundChatRejectsUnknownKey
#[tokio::test]
async fn playground_chat_rejects_unknown_key() {
    let (env, _up) = Env::provider().await;
    let res = env
        .post("/api/playground/chat", &playground_body(json!({"keyId": "no-such-key"})))
        .await;
    assert_eq!(res.status, 400, "unknown key: {}", res.trunc());
}

// go: internal/integration/playground_test.go::TestPlaygroundChatRequiresDashboardAuth
#[tokio::test]
async fn playground_chat_requires_dashboard_auth() {
    let (env, _up) = Env::provider().await;
    env.repo
        .update_settings_raw(json!({"requireLogin": true}).as_object().expect("settings"))
        .expect("set requireLogin");
    let anonymous = env
        .req(Method::POST, "/api/playground/chat")
        .json(&playground_body(json!({})))
        .no_auth()
        .send()
        .await;
    assert_eq!(anonymous.status, 401, "anonymous: {}", anonymous.trunc());

    let session = busbar_auth::sign_session(
        &env.state.auth.jwt_secret,
        SystemTime::now(),
        busbar_auth::TOKEN_TTL,
        0,
        "",
    )
    .expect("sign session");
    let res = env
        .req(Method::POST, "/api/playground/chat")
        .json(&playground_body(json!({})))
        .no_auth()
        .header("cookie", &format!("{}={session}", busbar_auth::COOKIE_NAME))
        .send()
        .await;
    assert_eq!(res.status, 200, "session: {}", res.trunc());
}

fn schedule(anchor: &str, window_hours: f64, slots: f64) -> Value {
    json!({"enabled": true, "anchor": anchor, "timezone": "UTC", "windowHours": window_hours, "slotsPerDay": slots})
}

async fn put_settings(env: &Env, body: Value) {
    env.put("/api/settings", &body).await.assert_status(200);
}

async fn read_auto_ping(env: &Env) -> Value {
    let res = env.get("/api/settings").await;
    res.assert_status(200);
    res.json()["claudeAutoPing"].clone()
}

// go: internal/integration/settings_schedule_test.go::TestSettingsScheduleRoundTrip
#[tokio::test]
async fn settings_schedule_round_trip() {
    let env = Env::new();
    put_settings(
        &env,
        json!({"claudeAutoPing": {"schedules": {"conn-1": schedule("09:30", 5.0, 3.0)}}}),
    )
    .await;
    let got = read_auto_ping(&env).await;
    let sched = &got["schedules"]["conn-1"];
    assert!(sched.is_object(), "claudeAutoPing.schedules has no conn-1; got {got}");
    assert_eq!(sched["enabled"], true);
    assert_eq!(sched["anchor"], "09:30");
    assert_eq!(sched["timezone"], "UTC");
    assert_eq!(sched["windowHours"].as_f64(), Some(5.0));
    assert_eq!(sched["slotsPerDay"].as_i64(), Some(3));
}

// go: internal/integration/settings_schedule_test.go::TestSettingsScheduleIsIndependentOfTheSwitch
#[tokio::test]
async fn settings_schedule_is_independent_of_the_switch() {
    let env = Env::new();
    put_settings(
        &env,
        json!({"claudeAutoPing": {"schedules": {"conn-1": schedule("09:30", 5.0, 3.0)}}}),
    )
    .await;
    put_settings(&env, json!({"claudeAutoPing": {"connections": {"conn-1": false}}})).await;
    let got = read_auto_ping(&env).await;
    assert_ne!(got["connections"]["conn-1"], true, "connections[conn-1] = true after writing false");
    assert!(
        got["schedules"]["conn-1"].is_object(),
        "a connections-only write deleted the schedule: {got}"
    );

    put_settings(
        &env,
        json!({"claudeAutoPing": {"schedules": {"conn-1": schedule("10:15", 4.0, 2.0)}}}),
    )
    .await;
    let got = read_auto_ping(&env).await;
    assert_ne!(got["connections"]["conn-1"], true, "a schedules-only write switched connections[conn-1] back on");
    assert_eq!(got["schedules"]["conn-1"]["anchor"], "10:15", "want the updated anchor");
}

// go: internal/integration/settings_schedule_test.go::TestSettingsScheduleRejectsBadPayload
#[tokio::test]
async fn settings_schedule_rejects_bad_payload() {
    let env = Env::new();
    put_settings(
        &env,
        json!({"claudeAutoPing": {"schedules": {"conn-1": schedule("09:30", 5.0, 3.0)}}}),
    )
    .await;
    let cases = [
        ("schedules is not an object", json!({"claudeAutoPing": {"schedules": []}})),
        (
            "connection value is not a bool",
            json!({"claudeAutoPing": {"connections": {"conn-2": "on"}}}),
        ),
        ("auto-ping is not an object", json!({"claudeAutoPing": "on"})),
    ];
    for (name, body) in cases {
        let res = env.put("/api/settings", &body).await;
        assert_eq!(res.status, 400, "{name}: {}", res.trunc());
    }
    let got = read_auto_ping(&env).await;
    assert_eq!(
        got["schedules"]["conn-1"]["anchor"], "09:30",
        "stored schedule changed after refused payloads: {got}"
    );
}

// go: internal/integration/settings_schedule_test.go::TestSettingsScheduleNormalizesOnWrite
#[tokio::test]
async fn settings_schedule_normalizes_on_write() {
    let env = Env::new();
    put_settings(
        &env,
        json!({"claudeAutoPing": {"schedules": {"conn-1": schedule("09:30", 48.0, 99.0)}}}),
    )
    .await;
    let sched = read_auto_ping(&env).await["schedules"]["conn-1"].clone();
    assert_eq!(sched["windowHours"].as_f64(), Some(24.0), "want it clamped to 24: {sched}");
    assert_eq!(sched["slotsPerDay"].as_i64(), Some(1), "want 1 (floor(24/24)): {sched}");
}

fn seed_usage(env: &Env, age_days: i64, client_key: &str, prompt: i64, completion: i64) {
    let stamp = (chrono::Utc::now() - chrono::Duration::days(age_days))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    sql_exec(
        env,
        "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, clientKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES (?, 'deepseek', 'deepseek-chat', 'c1', 'cred', ?, '/v1/chat/completions', ?, ?, 0.01, 'success', '{}', '')",
        &[&stamp, &client_key, &prompt, &completion],
    );
}

fn ledger_rows(env: &Env) -> i64 {
    sql_scalar(env, "SELECT COUNT(*) FROM usageHistory")
}

async fn anonymous(env: &Env, method: Method, path: &str, body: Option<Value>) -> Res {
    let mut request = env.req(method, path).no_auth();
    if let Some(body) = body {
        request = request.json(&body);
    }
    request.send().await
}

async fn chat_as(env: &Env, key: &str) -> Res {
    env.req(Method::POST, "/v1/chat/completions")
        .json(&chat_body("deepseek/deepseek-chat", false))
        .api_key(key)
        .send()
        .await
}

fn login_off(env: &Env) {
    env.repo
        .update_settings_raw(json!({"requireLogin": false}).as_object().expect("settings"))
        .expect("disable login");
}

// go: internal/integration/storage_maintenance_test.go::TestStorageMaintenanceWorksWithoutAdminCredential
#[tokio::test]
async fn storage_maintenance_works_without_admin_credential() {
    let env = Env::new();
    login_off(&env);
    seed_usage(&env, 90, "cred", 100, 50);

    let dry = anonymous(
        &env,
        Method::POST,
        "/api/settings/database/prune-usage?dryRun=1&days=30",
        Some(json!({"days": 30})),
    )
    .await;
    assert_eq!(dry.status, 200, "dry run without an admin credential: {}", dry.trunc());
    let preview = dry.json();
    assert_eq!(preview["dryRun"], true, "expected dryRun=true: {preview}");
    assert_eq!(preview["wouldDelete"], 1, "dry run would delete: {preview}");

    let prune = anonymous(&env, Method::POST, "/api/settings/database/prune-usage", Some(json!({"days": 30}))).await;
    assert_eq!(prune.status, 200, "prune-usage without an admin credential: {}", prune.trunc());
    let out = prune.json();
    assert!(out["success"] == true && out["pruned"] == 1, "unexpected prune result: {out}");
    assert_eq!(ledger_rows(&env), 0, "usageHistory rows after the prune");

    for path in ["/api/settings/database/prune", "/api/settings/database/vacuum"] {
        let got = anonymous(&env, Method::POST, path, None).await;
        assert_eq!(got.status, 200, "POST {path} without an admin credential: {}", got.trunc());
    }
    let export = anonymous(&env, Method::GET, "/api/settings/database", None).await;
    assert_eq!(export.status, 401, "anonymous backup export carries every key: {}", export.trunc());
}

// go: internal/integration/storage_maintenance_test.go::TestAnonymousPruneStillCarriesKeyQuota
#[tokio::test]
async fn anonymous_prune_still_carries_key_quota() {
    let env = Env::new();
    login_off(&env);
    let (id, plaintext) = env.limit_key("anon-prune").await;
    env.put(&format!("/api/keys/{id}"), &json!({"tokenQuota": 100}))
        .await
        .assert_status(200);
    seed_usage(&env, 90, &busbar_chat::usage_log::mask_api_key(&plaintext), 150, 50);

    let used_before = env.key_usage_from_list(&id).await;
    assert_eq!(used_before, 200, "usedTokens before the prune");
    let prune = anonymous(&env, Method::POST, "/api/settings/database/prune-usage", Some(json!({"days": 30}))).await;
    assert_eq!(prune.status, 200, "prune-usage: {}", prune.trunc());
    let used_after = env.key_usage_from_list(&id).await;
    assert_eq!(used_after, used_before, "the prune refunded the key");
    let rejected = env
        .req(Method::POST, "/v1/chat/completions")
        .json(&chat_body("deepseek/deepseek-chat", false))
        .api_key(&plaintext)
        .send()
        .await;
    assert_eq!(rejected.status, 429, "request through the exhausted key: {}", rejected.trunc());
}

// go: internal/integration/ledger_prune_quota_test.go::TestLedgerPrunePreservesKeyQuotaEnforcement
#[tokio::test]
async fn ledger_prune_preserves_key_quota_enforcement() {
    let (env, _up) = Env::provider().await;
    let (id, plaintext) = env.limit_key("ledger-prune").await;
    env.put(&format!("/api/keys/{id}"), &json!({"tokenQuota": 100}))
        .await
        .assert_status(200);
    seed_usage(&env, 60, &busbar_chat::usage_log::mask_api_key(&plaintext), 150, 50);

    let rejected_before = chat_as(&env, &plaintext).await;
    assert_eq!(rejected_before.status, 429, "expected 429 before prune: {}", rejected_before.trunc());
    let used_before = env.key_usage_from_list(&id).await;
    assert_eq!(used_before, 200, "usedTokens before prune");

    let prune = env
        .req(Method::POST, "/api/settings/database/prune-usage")
        .json(&json!({"days": 30}))
        .no_auth()
        .header(busbar_auth::CLI_TOKEN_HEADER, &env.state.auth.cli_token)
        .send()
        .await;
    prune.assert_status(200);
    let out = prune.json();
    assert!(
        out["success"] == true && out["pruned"] == 1 && out["carriedTokens"] == 200,
        "unexpected prune result: {out}"
    );

    let rejected_after = chat_as(&env, &plaintext).await;
    assert_eq!(
        rejected_after.status, 429,
        "the key was un-exhausted by the ledger prune: {}",
        rejected_after.trunc()
    );
    assert_eq!(env.key_usage_from_list(&id).await, used_before, "usedTokens after prune");

    let before_refused = ledger_rows(&env);
    let unauthorised = env
        .req(Method::POST, "/api/settings/database/prune-usage")
        .api_key(&env.api_key)
        .json(&json!({"days": 30}))
        .send()
        .await;
    // The default env key is an engine key, not an admin credential.
    assert_ne!(unauthorised.status, 200, "prune-usage accepted a caller with no admin credential");
    assert_eq!(ledger_rows(&env), before_refused, "a refused prune must delete nothing");
}
