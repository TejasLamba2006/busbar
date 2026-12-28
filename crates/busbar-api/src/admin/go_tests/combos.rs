use axum::http::StatusCode;
use serde_json::{Value, json};

use super::super::test_support::{call, test_state};

#[tokio::test]
async fn combo_create_read_update_matches_dashboard_contract() {
    let (_file, state) = test_state();
    // The create reconciles at once, so a rule-owned member must still exist to survive it.
    state
        .repo
        .create_provider_connection("c1", "openai", "apikey", "fixture", None, &serde_json::Map::new())
        .unwrap();
    let create = json!({
        "name": "managed",
        "models": ["openai/gpt-4o"],
        "strategy": "fallback",
        "customPrompt": "keep this",
        "matchRules": [{"id":"rule-1","pattern":"openai/gpt-4o","resolved":["openai/gpt-4o"]}],
        "fallbackStatusCodes": [429, 503]
    });
    let (status, created) = call(&state, "POST", "/api/combos", Some(&create.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();

    let (status, list) = call(&state, "GET", "/api/combos", None).await;
    assert_eq!(status, StatusCode::OK);
    let combo = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    // matchRules is the raw JSON string (Go models.Combo.MatchRules).
    let rules: Value = serde_json::from_str(combo["matchRules"].as_str().unwrap()).unwrap();
    assert_eq!(rules[0]["id"], "rule-1");
    assert_eq!(combo["autoMembers"], json!(["openai/gpt-4o"]));

    let (status, updated) = call(&state, "PUT", &format!("/api/combos/{id}"), Some("{}")).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let combo = state.repo.get_combo_by_id(id).unwrap().unwrap();
    assert_eq!(combo.strategy, "fallback");
    assert_eq!(combo.name, "managed");
    assert_eq!(combo.custom_prompt, "");
    assert!(combo.match_rules.contains("rule-1"));
    assert_eq!(
        state
            .repo
            .combo_fallback_status_codes_by_name("managed")
            .unwrap(),
        "[429,503]"
    );
}
