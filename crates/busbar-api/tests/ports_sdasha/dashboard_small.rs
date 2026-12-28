use axum::http::StatusCode;
use serde_json::json;

use crate::support::{call, state};

// go: internal/handlers/dashboard/jobs_test.go::TestJobsRouteAnswersDataEnvelope
#[tokio::test]
async fn jobs_route_answers_an_empty_data_envelope() {
    let (_file, state) = state();
    let (status, body) = call(&state, "GET", "/api/jobs", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"], json!([]), "{body}");
}

// go: internal/handlers/dashboard/evals_test.go::TestHandleGetEvals_ListsBuiltinAndCustom
#[tokio::test]
async fn get_evals_lists_builtin_and_custom_suites() {
    let (_file, state) = state();
    let suite = json!({"id":"mine","name":"Mine","cases":[{"name":"n","input":{"messages":[{"role":"user","content":"hi"}]},"expected":{"strategy":"contains","value":"hi"}}]});
    let (status, saved) = call(&state, "POST", "/api/evals/suites", Some(&suite.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let (status, payload) = call(&state, "GET", "/api/evals", None).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let find = |id: &str| {
        payload["suites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|suite| suite["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("suite {id} missing: {payload}"))
    };
    let golden = find("golden-set");
    assert_eq!((golden["source"].as_str(), golden["caseCount"].as_i64()), (Some("builtin"), Some(10)));
    let mine = find("mine");
    assert_eq!((mine["source"].as_str(), mine["caseCount"].as_i64()), (Some("custom"), Some(1)));
    assert_eq!(payload["recentRuns"].as_array().map(Vec::len), Some(0));
}

// go: internal/handlers/dashboard/compression_analytics_test.go::TestHandleGetCompressionAnalytics
#[tokio::test]
async fn compression_analytics_summarises_the_window() {
    let (_file, state) = state();
    let record = busbar_db::usage::CompressionAnalyticsRecord {
        timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        provider: "anthropic".into(),
        mode: "rtk".into(),
        original_tokens: 1200,
        compressed_tokens: 800,
        tokens_saved: 400,
        duration_ms: 45,
        request_id: "req-1".into(),
        actual_prompt_tokens: 800,
        actual_completion_tokens: 200,
        actual_total_tokens: 1000,
        ..Default::default()
    };
    state.repo.insert_compression_analytics(&record, &|_, _| None).unwrap();

    let (status, summary) = call(&state, "GET", "/api/analytics/compression?since=24h", None).await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["totalRequests"], 1);
    assert_eq!(summary["totalTokensSaved"], 400);
    assert_eq!(summary["byMode"]["rtk"]["tokensSaved"], 400);
}
