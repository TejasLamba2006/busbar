//! Batch of ported Go tests.

use crate::support::{call, state};

// go: internal/handlers/dashboard/skills_search_test.go::TestHandleSkillsSearchRejectsBadQueries
#[tokio::test]
async fn skills_search_rejects_bad_queries() {
    let (_file, state) = state();
    for (name, uri, expected) in [
        ("missing q", "/api/skills/search", "q is required"),
        ("empty q", "/api/skills/search?q=%20%20", "q is required"),
        (
            "oversized q",
            &format!("/api/skills/search?q={}", "a".repeat(65)),
            "at most",
        ),
    ] {
        let response = call(&state, "GET", uri, None).await;
        assert_eq!(response.status.as_u16(), 400, "{name}: {}", response.text());
        assert!(response.text().contains(expected), "{name}: {}", response.text());
    }

    let response = call(&state, "POST", "/api/skills/search", None).await;
    assert_eq!(response.status.as_u16(), 405);
}

// go: internal/handlers/dashboard/skills_search_test.go::TestHandleSkillsFeaturedReturnsCuratedList
#[tokio::test]
async fn skills_featured_returns_curated_list() {
    let (_file, state) = state();
    let response = call(&state, "GET", "/api/skills/featured", None).await;
    assert_eq!(response.status.as_u16(), 200);
    let skills = response.json()["skills"].as_array().unwrap().clone();
    assert!(skills.len() >= 5, "featured list too short: {}", skills.len());
    for skill in skills {
        assert!(!skill["repo"].as_str().unwrap_or_default().is_empty());
        assert!(!skill["install"].as_str().unwrap_or_default().is_empty());
        assert!(skill["repo"].as_str().unwrap_or_default().contains('/'));
    }
}

// go: internal/handlers/dashboard/tokensaver_test.go::TestDashboard_HandleTestRTK
#[tokio::test]
async fn tokensaver_rtk_test_reports_git_compression() {
    let (_file, state) = state();
    let response = call(
        &state,
        "POST",
        "/api/tokensaver/rtk/test",
        Some(r#"{"text":"diff --git a/foo.go b/foo.go\n--- a/foo.go\n+++ b/foo.go\n@@ -1 +1 @@\n-old\n+new"}"#),
    )
    .await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    let result = response.json();
    assert_eq!(result["detectedCategory"], "git");
    assert!(result["originalTokens"].is_number());
    assert!(result["compressedTokens"].is_number());
}

// go: internal/handlers/dashboard/tokensaver_test.go::TestDashboard_HandleGetRTKFilters
#[tokio::test]
async fn tokensaver_rtk_filters_include_expected_catalog() {
    let (_file, state) = state();
    let response = call(&state, "GET", "/api/tokensaver/rtk/filters", None).await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    let filters = response.json()["filters"].as_array().unwrap().clone();
    assert_eq!(filters.len(), 68);
    for id in [
        "ping",
        "build-go",
        "build-cpp",
        "build-ninja",
        "test-coverage",
        "kubectl-logs",
        "hexdump",
    ] {
        assert!(filters.iter().any(|filter| filter["id"] == id), "missing filter {id}");
    }
}

// go: internal/handlers/dashboard/tokensaver_test.go::TestDashboard_HandleTestCaveman_PromptPreview
#[tokio::test]
async fn tokensaver_caveman_preview_uses_indonesian_prompt() {
    let (_file, state) = state();
    let response = call(
        &state,
        "POST",
        "/api/tokensaver/caveman/test",
        Some(r#"{"level":"full","language":"id"}"#),
    )
    .await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    assert!(response.json()["text"].as_str().unwrap().contains("manusia purba"));
}

// go: internal/handlers/dashboard/tokensaver_test.go::TestDashboard_HandleTestCaveman_InputCompression
#[tokio::test]
async fn tokensaver_caveman_compresses_input() {
    let (_file, state) = state();
    let response = call(
        &state,
        "POST",
        "/api/tokensaver/caveman/test",
        Some(r#"{"text":"Hello, can you please help me to fix the database bug? Thank you!"}"#),
    )
    .await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    let result = response.json();
    let text = result["text"].as_str().unwrap();
    assert!(text.contains("fix the database bug?"), "{text}");
    let original = result["originalTokens"].as_u64().unwrap();
    let compressed = result["compressedTokens"].as_u64().unwrap();
    assert!(original > compressed, "original={original}, compressed={compressed}");
    assert!(result["savedPct"].as_f64().unwrap() > 0.0);
}
