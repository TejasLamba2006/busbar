//! Batch of ported Go tests: usage stats breakdowns and the live usage stream.

use std::{sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{Method, Request},
};
use chrono::{Local, TimeZone, Utc};
use http_body_util::BodyExt;
use busbar_db::usage::UsageHistoryWrite;
use busbar_policy::usagetracker::BreakerSnapshot;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::Env;

/// An env whose dashboard answers without a login, as the Go handler tests call it directly.
fn open_env() -> Env {
    let env = Env::new();
    env.patch_settings(json!({"requireLogin": false, "requireApiKey": false}));
    env
}

fn exec(env: &Env, sql: &str, params: &[&dyn rusqlite::ToSql]) {
    env.db
        .with(|conn| {
            conn.execute(sql, params)
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        })
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

async fn stats(env: &Env, period: &str) -> Value {
    let res = env.get(&format!("/api/usage/stats?period={period}")).await;
    assert_eq!(res.status, 200, "period={period}: status = {}, body {}", res.status, res.trunc());
    res.json()
}

// A daily window aggregates usageDaily rows, which are keyed by date and carry no time of day.
// LastUsed stays empty there rather than being invented, and the field stays out of the payload.
// go: internal/handlers/usage_stats_provider_test.go::TestHandleUsageStats_DailyByProviderHasNoLastUsed
#[tokio::test]
async fn usage_stats_daily_by_provider_has_no_last_used() {
    let env = open_env();
    let daily = r#"{
        "byProvider": {"openai": {"requests": 5, "promptTokens": 100, "completionTokens": 50, "cost": 0.002}}
    }"#;
    exec(&env, "INSERT INTO usageDaily (dateKey, data) VALUES ('2026-10-14', ?)", &[&daily]);

    let resp = stats(&env, "7d").await;
    let item = resp["byProvider"]
        .get("openai")
        .unwrap_or_else(|| panic!("missing openai in byProvider: {}", resp["byProvider"]));
    assert_eq!(item["requests"], 5, "requests");
    assert!(
        item.get("lastUsed").is_none_or(|last_used| last_used == ""),
        "lastUsed = {}, want empty for a daily window",
        item["lastUsed"]
    );
}

// go: internal/handlers/usage_stats_success_rate_test.go::TestUsageStats_CalculatesSuccessRate
#[tokio::test]
async fn usage_stats_calculates_the_success_rate() {
    let env = open_env();
    // 3 successful requests in usageHistory and 1 error request in requestDetails.
    for _ in 0..3 {
        let mut row = history("openai", "gpt-4o", "sk-1", 10, 10, 0.01);
        row.connection_id = "c1".into();
        env.repo.insert_usage_history(&row).expect("insert success");
    }
    env.repo
        .insert_request_detail("req-err-1", "openai", "gpt-4o", "c1", "error", "{}")
        .expect("insert error");

    let resp = stats(&env, "24h").await;
    assert_eq!(resp["totalRequests"], 4, "expected 4 total requests, got {}", resp["totalRequests"]);
    assert_eq!(resp["totalErrors"], 1, "expected 1 total error, got {}", resp["totalErrors"]);
    assert_eq!(resp["successRate"], 75.0, "expected 75% success rate, got {}", resp["successRate"]);
}

fn history(provider: &str, model: &str, api_key: &str, prompt: i64, completion: i64, cost: f64) -> UsageHistoryWrite {
    UsageHistoryWrite {
        provider: provider.into(),
        model: model.into(),
        connection_id: "conn-1".into(),
        api_key: api_key.into(),
        endpoint: "/v1/chat/completions".into(),
        prompt_tokens: prompt,
        completion_tokens: completion,
        cost,
        status: "success".into(),
        tokens: "{}".into(),
        meta: "{}".into(),
        ..UsageHistoryWrite::default()
    }
}

/// The form of an API key safe to persist (Go `handlerutil.MaskAPIKey`).
fn mask_api_key(key: &str) -> String {
    let trimmed: Vec<char> = key.trim().chars().collect();
    if trimmed.len() <= 8 {
        return "***".into();
    }
    format!(
        "{}***{}",
        trimmed[..8].iter().collect::<String>(),
        trimmed[trimmed.len() - 4..].iter().collect::<String>()
    )
}

// Rows recorded with input_tokens/output_tokens in the tokens JSON blob (embeddings, Gemini) are
// counted in the 24h and today stats when the promptTokens/completionTokens columns are 0, and the
// API key lookup trims whitespace while the key-name fallback shows a masked key.
// go: internal/handlers/usage_stats_tokens_fallback_test.go::TestUsageStats_InputTokensFallback
#[tokio::test]
async fn usage_stats_input_tokens_fallback() {
    let env = open_env();
    let clean_key = "sk-8b71f86e0a1f2fb5-nhz496-cfa1c800";
    let whitespace_key = format!("  {clean_key}  ");
    let unknown_key = "  sk-unknown-user-machine1-tail9999  ";
    let short_key = "  abcdefgh  ";
    env.repo
        .create_api_key(busbar_db::repo::CreateApiKeyParams {
            id: "id-1".into(),
            key: clean_key.into(),
            name: Some("Team Laptop".into()),
            machine_id: Some("machine-1".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("create api key");

    let now = Utc::now();
    let local = Local::now();
    let midnight = Local
        .from_local_datetime(&local.date_naive().and_hms_opt(0, 0, 0).unwrap())
        .earliest()
        .unwrap();
    if local - midnight < chrono::Duration::hours(1) {
        eprintln!("local midnight is only {} ago: a row at -1h falls outside today", local - midnight);
        return;
    }
    let stamp = |age: chrono::Duration| (now - age).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    // Row 1: the columns are 0, the tokens JSON carries input_tokens & output_tokens, and the
    // apiKey has surrounding whitespace.
    exec(&env, "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens) VALUES (?, ?, ?, ?, ?, '/v1/chat/completions', 0, 0, 0.05, 'success', ?)", &[
        &stamp(chrono::Duration::hours(1)), &"gemini", &"gemini-2.5-flash", &"conn-1", &whitespace_key, &r#"{"input_tokens":150,"output_tokens":75}"#,
    ]);
    // Row 2: an unknown key with surrounding whitespace, also the input_tokens fallback.
    exec(&env, "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens) VALUES (?, ?, ?, ?, ?, '/v1/embeddings', 0, 0, 0.01, 'success', ?)", &[
        &stamp(chrono::Duration::minutes(30)), &"openai", &"text-embedding-3-small", &"conn-2", &unknown_key, &r#"{"input_tokens":50,"output_tokens":25}"#,
    ]);
    // Row 3: a short key with surrounding whitespace; the masked name must not leak the raw key.
    exec(&env, "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens) VALUES (?, ?, ?, ?, ?, '/v1/chat/completions', 10, 5, 0.01, 'success', ?)", &[
        &stamp(chrono::Duration::minutes(15)), &"openai", &"gpt-4o", &"conn-3", &short_key, &r#"{"prompt_tokens":10,"completion_tokens":5}"#,
    ]);

    for period in ["24h", "today"] {
        let resp = stats(&env, period).await;
        assert_eq!(resp["totalPromptTokens"], 210, "{period}: TotalPromptTokens, want 210 (150+50+10)");
        assert_eq!(resp["totalCompletionTokens"], 105, "{period}: TotalCompletionTokens, want 105 (75+25+5)");

        let gemini = &resp["byProvider"]["gemini"];
        assert!(
            gemini["promptTokens"] == 150 && gemini["completionTokens"] == 75,
            "{period}: gemini provider tokens = prompt {} / compl {}, want 150 / 75",
            gemini["promptTokens"],
            gemini["completionTokens"]
        );

        let (mut named, mut unknown, mut short) = (false, false, false);
        let expected_unknown_mask = mask_api_key(unknown_key);
        for item in resp["byApiKey"].as_object().expect("byApiKey").values() {
            // apiKeyKey is masked and never leaks the raw key.
            assert_eq!(item["apiKeyKey"], item["apiKeyMasked"], "{period}: ApiKeyKey must equal ApiKeyMasked");
            let key = item["apiKeyKey"].as_str().unwrap_or_default();
            assert!(
                key != clean_key && key != unknown_key && key != short_key,
                "{period}: ApiKeyKey {key:?} leaked raw key"
            );
            let name = item["keyName"].as_str().unwrap_or_default();
            let tokens = (&item["promptTokens"], &item["completionTokens"]);
            if name == "Team Laptop" {
                named = true;
                assert!(tokens.0 == 150 && tokens.1 == 75, "{period}: Team Laptop tokens = {tokens:?}, want 150 / 75");
            }
            if name == expected_unknown_mask {
                unknown = true;
                assert!(tokens.0 == 50 && tokens.1 == 25, "{period}: unknown key tokens = {tokens:?}, want 50 / 25");
            }
            if name == "a***" {
                short = true;
                assert_eq!(item["apiKeyMasked"], "a***", "{period}: short key ApiKeyMasked");
                assert!(tokens.0 == 10 && tokens.1 == 5, "{period}: short key tokens = {tokens:?}, want 10 / 5");
            }
        }
        assert!(named, "{period}: expected a byApiKey bucket named 'Team Laptop', got: {}", resp["byApiKey"]);
        assert!(
            unknown,
            "{period}: expected a byApiKey bucket named {expected_unknown_mask:?} (masked key fallback), got: {}",
            resp["byApiKey"]
        );
        assert!(short, "{period}: expected a byApiKey bucket named 'a***' for the short key, got: {}", resp["byApiKey"]);
    }
}

// ---- the live usage stream ----

/// An open `/api/usage/stream` connection read one SSE event at a time.
struct Stream {
    body: Body,
    pending: String,
}

impl Stream {
    async fn open(env: &Env) -> Stream {
        let router = busbar_server::build_router(env.state.clone());
        let response = router
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/usage/stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("stream response");
        assert_eq!(response.status().as_u16(), 200, "expected 200");
        let content_type = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
        assert!(content_type.contains("text/event-stream"), "expected text/event-stream, got {content_type}");
        Stream { body: response.into_body(), pending: String::new() }
    }

    /// The next `data:` event, parsed.
    async fn next(&mut self, within: Duration) -> Value {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            while let Some(end) = self.pending.find("\n\n") {
                let block: String = self.pending.drain(..end + 2).collect();
                if let Some(data) = block.lines().find_map(|line| line.strip_prefix("data: ")) {
                    return serde_json::from_str(data).unwrap_or_else(|e| panic!("unmarshal {data:?}: {e}"));
                }
            }
            let frame = tokio::time::timeout_at(deadline, self.body.frame())
                .await
                .expect("an event within the deadline")
                .expect("the stream stays open")
                .expect("frame without error");
            if let Ok(data) = frame.into_data() {
                self.pending.push_str(&String::from_utf8_lossy(&data));
            }
        }
    }
}

// go: internal/handlers/usage_stream_test.go::TestHandleUsageStream
#[tokio::test]
async fn usage_stream_sends_the_initial_state_then_updates() {
    let env = open_env();
    let mut stream = Stream::open(&env).await;

    // 1. The initial state.
    let initial = stream.next(Duration::from_secs(2)).await;
    assert!(initial.get("activeRequests").is_some(), "initial payload: {initial}");

    // 2. A pending request in the tracker is broadcast.
    env.state
        .chat
        .tracker
        .with(|tracker| tracker.track_pending("gemini-2.5-flash", "antigravity", "conn_test", true));
    let update = stream.next(Duration::from_secs(2)).await;
    assert!(
        update["activeRequests"].as_array().is_some_and(|active| !active.is_empty()),
        "expected at least 1 active request in the update payload: {update}"
    );
    env.state
        .chat
        .tracker
        .with(|tracker| tracker.track_pending("gemini-2.5-flash", "antigravity", "conn_test", false));
}

// The usage stream carries the resilience layer's per-egress breaker state, so an operator watching
// the request flow sees an egress go OPEN beside the requests that stopped being served. It is also
// the only place the wiring is exercised: without the hook the boot installs, the field is silently
// absent and the dashboard's panel stays empty while the breaker blocks traffic.
// go: internal/handlers/usage_stream_test.go::TestUsageStreamCarriesBreakerSnapshots
#[tokio::test]
async fn usage_stream_carries_breaker_snapshots() {
    let env = open_env();
    let tracker = env.state.chat.tracker.clone();
    // A hook that reports nothing must yield no snapshots rather than failing the stream.
    tracker.set_breaker_status(Some(Arc::new(Vec::<BreakerSnapshot>::new)));

    let mut stream = Stream::open(&env).await;
    let initial = stream.next(Duration::from_secs(2)).await;
    // No breakers: the field is omitted entirely, so the dashboard's existing consumers see no
    // change and no empty array.
    assert!(initial.get("breakers").is_none(), "breakers = {}, want none when no breaker is reported", initial["breakers"]);

    // With snapshots present they must survive the round trip with their state legible. Installing
    // the hook does not broadcast: its first appearance on the wire is the next broadcast, which
    // the tracker change below triggers.
    tracker.set_breaker_status(Some(Arc::new(|| {
        vec![BreakerSnapshot {
            name: "deepseek|pool-a".into(),
            state: "OPEN".into(),
            failure_count: 5,
            success_count: 0,
            retry_after_ms: 12345,
        }]
    })));
    tracker.with(|tracker| tracker.track_pending("m", "p", "c", true));

    // The very next frame can be a stale broadcast that predates the hook installed above, so skip
    // frames until the snapshot arrives.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut update = Value::Null;
    while tokio::time::Instant::now() < deadline {
        let payload = stream.next(deadline - tokio::time::Instant::now()).await;
        if payload["breakers"].as_array().is_some_and(|breakers| breakers.len() == 1) {
            update = payload;
            break;
        }
    }
    let breakers = update["breakers"].as_array().unwrap_or_else(|| panic!("breaker snapshot did not arrive within 2s"));
    let b = &breakers[0];
    assert!(
        b["name"] == "deepseek|pool-a" && b["state"] == "OPEN" && b["retryAfterMs"] == 12345,
        "breaker = {b}, want deepseek|pool-a OPEN retryAfter 12345"
    );
    assert_eq!(b["failureCount"], 5, "failureCount");
    tracker.with(|tracker| tracker.track_pending("m", "p", "c", false));
}
