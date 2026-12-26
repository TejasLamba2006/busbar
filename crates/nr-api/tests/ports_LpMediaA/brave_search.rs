//! Ports of `brave_search_test.go` through URL-builder and public search route.

use crate::support::*;
use serde_json::json;

// go: internal/handlers/media/brave_search_test.go::TestHandleSearch_BraveSendsQueryParamsNoBody
#[tokio::test]
async fn brave_search_uses_get_query_and_raw_key() {
    let (base, log) = mock(|seen| {
        if seen.method == "GET" && seen.query.contains("q=golang+proxy") {
            json_reply(200, r#"{"web":{"results":[{"title":"Brave","url":"https://example.com/brave","description":"hit"}]}}"#)
        } else {
            json_reply(422, r#"{"error":"bad request"}"#)
        }
    }).await;
    let (_dir, state) = state();
    seed_connection(&state, "brave-key", "brave-search", "apikey", 1, json!({"apiKey":"brave-test-key","baseUrl":base}));
    let out = post_json(&state, "/v1/search", r#"{"model":"brave-search/search","query":"golang proxy","max_results":5}"#).await;
    assert_eq!(out.0, 200, "{}", text(&out));
    let seen = log.first();
    assert_eq!(seen.method, "GET");
    assert_eq!(seen.query, "count=5&q=golang+proxy");
    assert_eq!(seen.header("x-subscription-token"), "brave-test-key");
    assert!(seen.body.is_empty());
    assert!(text(&out).contains("Brave"));
}

// go: internal/handlers/media/brave_search_test.go::TestHandleSearch_BraveMissingQueryIsBadRequest
#[tokio::test]
async fn brave_missing_query_is_rejected_before_dial() {
    let (base, log) = mock_json("{}").await;
    let (_dir, state) = state();
    seed_connection(&state, "brave-missing", "brave-search", "apikey", 1, json!({"apiKey":"key","baseUrl":base}));
    let out = post_json(&state, "/v1/search", r#"{"model":"brave-search/search"}"#).await;
    assert_eq!(out.0, 400, "{}", text(&out));
    assert_eq!(log.len(), 0);
}

// go: internal/handlers/media/brave_search_test.go::TestHandleSearch_BraveInComboSendsQueryParams
#[tokio::test]
async fn brave_combo_uses_get_query() {
    let (base, log) = mock(|seen| {
        assert_eq!(seen.method, "GET");
        assert!(seen.query.contains("q=golang+proxy"));
        assert!(seen.body.is_empty());
        json_reply(200, r#"{"web":{"results":[]}}"#)
    }).await;
    let (_dir, state) = state();
    seed_connection(&state, "brave-combo-key", "brave-search", "apikey", 1, json!({"apiKey":"key","baseUrl":base}));
    state.repo.create_combo("search-combo", "search-combo", Some("webSearch"), r#"["brave-search/search"]"#, "", "fallback").unwrap();
    let out = post_json(&state, "/v1/search", r#"{"model":"search-combo","query":"golang proxy"}"#).await;
    assert_eq!(out.0, 200, "{}", text(&out));
    assert_eq!(log.len(), 1);
}
