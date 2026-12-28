use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use busbar_policy::semanticcache::LookupCtx;
use serde_json::{Value, json};

use crate::support::{call, exec, state};

fn request(model: &str, content: &str) -> Value {
    json!({"model":model,"messages":[{"role":"user","content":content}]})
}

fn enabled_cache(state: &busbar_api::ApiState) -> &busbar_policy::semanticcache::Cache {
    state.chat.semantic_cache_enabled.store(true, Ordering::Relaxed);
    &state.chat.semantic_cache
}

fn store(cache: &busbar_policy::semanticcache::Cache, req: &Value, body: &str) {
    cache
        .store(&LookupCtx::default(), req, body.as_bytes(), "application/json")
        .unwrap();
}

// go: internal/handlers/dashboard/cache_test.go::TestHandleGetCache
#[tokio::test]
async fn get_cache_reports_semantic_hits_misses_and_prompt_cache() {
    let (_file, state) = state();
    let cache = enabled_cache(&state);
    let req = request("gpt-4o", "test query");
    store(cache, &req, r#"{"id":"chatcmpl-test","usage":{"completion_tokens":20,"total_tokens":50}}"#);
    assert!(cache.lookup(&LookupCtx::default(), &req).is_some());
    assert!(cache.lookup(&LookupCtx::default(), &request("gpt-4o", "not found")).is_none());

    let now = chrono::Utc::now().to_rfc3339();
    exec(
        &state,
        "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES (?, 'anthropic', 'claude-3-5', 'conn_1', 'key_1', '/v1/messages', 1200, 300, 0.05, 'success', ?, '{}')",
        &[&now, &r#"{"prompt_tokens":1200,"completion_tokens":300,"cached_tokens":1000,"cache_creation_input_tokens":100}"#],
    );

    let (status, resp) = call(&state, "GET", "/api/cache?trendHours=24", None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["semanticCache"]["hits"], 1);
    assert_eq!(resp["semanticCache"]["misses"], 1);
    assert_eq!(resp["semanticCache"]["tokensSaved"], 50);
    let prompt = &resp["promptCache"];
    assert_eq!(prompt["totalRequests"], 1);
    assert_eq!(prompt["totalCachedTokens"], 1000);
    assert_eq!(prompt["tokensSaved"], 1000);
    assert_eq!(prompt["byProvider"]["anthropic"]["cachedTokens"], 1000);
    assert!(!resp["trend"].as_array().unwrap().is_empty(), "{resp}");
}

// go: internal/handlers/dashboard/cache_test.go::TestHandleGetCache_PeriodBoundsTotalsAndTrend
#[tokio::test]
async fn get_cache_period_bounds_totals_and_trend() {
    let (_file, state) = state();
    let now = chrono::Utc::now();
    for (age_hours, prompt, cached) in [(2, 1000, 400), (72, 1000, 400)] {
        let ts = (now - chrono::Duration::hours(age_hours))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        exec(
            &state,
            "INSERT INTO usageHistory (timestamp, provider, model, promptTokens, completionTokens, tokens) VALUES (?, 'anthropic', 'claude', ?, 0, ?)",
            &[&ts, &prompt, &format!(r#"{{"cached_tokens":{cached}}}"#)],
        );
    }
    let read = |query: &'static str| {
        let state = state.clone();
        async move {
            let (status, resp) = call(&state, "GET", &format!("/api/cache{query}"), None).await;
            assert_eq!(status, StatusCode::OK, "{query}: {resp}");
            resp
        }
    };

    let day = read("?period=24h").await;
    assert_eq!(day["promptCache"]["totalRequests"], 1);
    assert_eq!(day["promptCache"]["period"], "24h");
    let trend_requests: i64 = day["trend"]
        .as_array()
        .unwrap()
        .iter()
        .map(|point| point["requests"].as_i64().unwrap())
        .sum();
    assert_eq!(trend_requests, 1, "the chart ignored the window: {day}");

    assert_eq!(read("?period=7d").await["promptCache"]["totalRequests"], 2);
    assert_eq!(read("?trendHours=24").await["promptCache"]["totalRequests"], 1);
}

// go: internal/handlers/dashboard/cache_test.go::TestHandleGetCacheEntries_And_Delete
#[tokio::test]
async fn cache_entries_list_delete_and_clear() {
    let (_file, state) = state();
    let cache = enabled_cache(&state);
    for content in ["a", "b", "c"] {
        store(cache, &request("gpt-4o", content), r#"{"id":"chatcmpl","usage":{"completion_tokens":10,"total_tokens":30}}"#);
    }

    let (status, list) = call(&state, "GET", "/api/cache/entries?page=1&limit=10", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["pagination"]["total"], 3);
    let entries = list["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    for field in ["id", "signature", "model", "hit_count", "tokens_saved", "created_at", "expires_at"] {
        assert!(entries[0].get(field).is_some(), "entry misses {field}: {list}");
    }

    let target = entries[0]["id"].as_str().unwrap();
    let (status, body) = call(&state, "DELETE", &format!("/api/cache/entries?id={target}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(cache.len(), 2);

    let (status, body) = call(&state, "DELETE", "/api/cache", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(cache.len(), 0);
}

// go: internal/handlers/dashboard/cache_test.go::TestHandleInvalidateSemanticCache
#[tokio::test]
async fn invalidate_semantic_cache_needs_a_filter_and_counts_removals() {
    let (_file, state) = state();
    let cache = enabled_cache(&state);
    for (model, content) in [("gpt-4o", "prompt one"), ("GPT-4o", "prompt two"), ("claude-3-5", "prompt three")] {
        store(cache, &request(model, content), r#"{"ok":true}"#);
    }

    let (status, body) = call(&state, "POST", "/api/cache/semantic/invalidate", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, inv) = call(&state, "POST", "/api/cache/semantic/invalidate", Some(r#"{"model":"gpt-4o"}"#)).await;
    assert_eq!(status, StatusCode::OK, "{inv}");
    assert_eq!(inv["invalidated"], 2, "{inv}");
    assert_eq!(inv["success"], true);
    assert_eq!(cache.len(), 1);

    let (status, body) = call(&state, "POST", "/api/cache/semantic/invalidate", Some(r#"{"prefix":"nope"}"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(cache.len(), 1);
}
