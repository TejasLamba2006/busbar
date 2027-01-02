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
    // Go cleared the prompt here.
    assert_eq!(combo.custom_prompt, "keep this");
    assert!(combo.match_rules.contains("rule-1"));
    assert_eq!(
        state
            .repo
            .combo_fallback_status_codes_by_name("managed")
            .unwrap(),
        "[429,503]"
    );
}

/// The dashboard's strategy menu sends the strategy alone.
#[tokio::test]
async fn an_update_without_a_prompt_keeps_the_combos_prompt() {
    let (_file, state) = test_state();
    let create = json!({"id": "c", "name": "mix", "models": ["openai/a", "openai/b"], "customPrompt": "Answer in French."});
    let (status, body) = call(&state, "POST", "/api/combos", Some(&create.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let prompt = || state.repo.get_combo_by_id("c").unwrap().unwrap().custom_prompt;
    for (update, want) in [
        (json!({"strategy": "round-robin"}), "Answer in French."),
        (json!({"customPrompt": "Answer in Hindi."}), "Answer in Hindi."),
        (json!({"customPrompt": ""}), ""),
    ] {
        let (status, body) = call(&state, "PUT", "/api/combos/c", Some(&update.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(prompt(), want, "after {update}");
    }
}

#[tokio::test]
async fn a_strategy_sent_to_the_combo_api_is_the_one_the_dashboard_setting_holds() {
    let (_file, state) = test_state();
    let create = json!({"id": "c", "name": "mix", "models": ["openai/a", "openai/b"], "strategy": "round-robin"});
    let (status, body) = call(&state, "POST", "/api/combos", Some(&create.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let routed = || busbar_chat::resolution::resolve_model(&state.chat, "mix").unwrap().strategy;
    let shown = || async { call(&state, "GET", "/api/settings", None).await.1["comboStrategies"]["mix"].clone() };
    assert_eq!(routed(), "round-robin");
    assert_eq!(shown().await["fallbackStrategy"], "round-robin");

    // The dashboard writes the settings; the API has to win over them and the other way round.
    let settings = json!({"comboStrategies": {"mix": {"strategy": "random", "fallbackStrategy": "random", "judgeModel": "openai/j"}}});
    call(&state, "PATCH", "/api/settings", Some(&settings.to_string())).await;
    let (status, _) = call(&state, "PUT", "/api/combos/c", Some(r#"{"strategy":"least-used"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(routed(), "least-used");
    assert_eq!(shown().await, json!({"fallbackStrategy": "least-used", "judgeModel": "openai/j"}));

    let (status, body) = call(&state, "PUT", "/api/combos/c", Some(r#"{"strategy":"fastest"}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    call(&state, "PUT", "/api/combos/c", Some(r#"{"strategy":"inherit"}"#)).await;
    assert_eq!(routed(), "fallback");
}

#[tokio::test]
async fn renaming_a_combo_moves_its_strategy_settings() {
    let (_file, state) = test_state();
    let create = json!({"id": "c", "name": "a", "models": ["openai/a", "openai/b"]});
    let (status, body) = call(&state, "POST", "/api/combos", Some(&create.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // "b" holds a leftover from an earlier combo; the renamed combo's own settings win.
    let settings = json!({"comboStrategies": {
        "a": {"fallbackStrategy": "fusion", "judgeModel": "openai/j", "budgetCalls": 5},
        "b": {"budgetCalls": 99}
    }});
    call(&state, "PATCH", "/api/settings", Some(&settings.to_string())).await;
    let before = call(&state, "GET", "/api/settings", None).await.1["comboStrategies"]["a"].clone();
    assert_eq!(before["judgeModel"], "openai/j");

    let (status, body) = call(&state, "PUT", "/api/combos/c", Some(r#"{"name":"b"}"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let after = call(&state, "GET", "/api/settings", None).await.1;
    assert_eq!(after["comboStrategies"]["b"], before);
    assert!(after["comboStrategies"].get("a").is_none(), "{after}");
}
