use axum::http::StatusCode;
use serde_json::json;

use super::super::test_support::{call, test_state};

async fn seed_connection(state: &crate::ApiState, id: &str, provider: &str) {
    state
        .repo
        .create_provider_connection(
            id,
            provider,
            "apikey",
            "fixture",
            None,
            &serde_json::Map::new(),
        )
        .unwrap();
}

// go: internal/handlers/dashboard/combos_model_ids_test.go::TestComboModelIDCoercion
#[tokio::test]
async fn combo_model_id_coercion_accepts_supported_shapes() {
    let (_file, state) = test_state();
    for (models, want) in [
        (json!([{"fullModel":"ag/gemini-3.8-flash","provider":"ag","model":"other"}]), vec!["ag/gemini-3.8-flash"]),
        (json!([{"provider":"cx","model":"gpt-6-sol"}]), vec!["cx/gpt-6-sol"]),
        (json!([{"fullModel":"ag/gemini-3.8-flash"},"ag/claude-sonnet-4-6"]), vec!["ag/gemini-3.8-flash", "ag/claude-sonnet-4-6"]),
        (json!(["openai/gpt-4o-mini"]), vec!["openai/gpt-4o-mini"]),
        (json!("[\"openai/gpt-4o-mini\",\"cx/gpt-6-sol\"]"), vec!["openai/gpt-4o-mini", "cx/gpt-6-sol"]),
        (json!([]), vec![]),
    ] {
        let id = uuid::Uuid::new_v4().to_string();
        let name = format!("combo-{}", uuid::Uuid::new_v4());
        let body = json!({"id":id,"name":name,"models":models});
        let (status, created) = call(&state, "POST", "/api/combos", Some(&body.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{models}: {created}");
        let stored = state.repo.get_combo_by_id(&id).unwrap().unwrap();
        let got: Vec<String> = serde_json::from_str(&stored.models).unwrap();
        assert_eq!(got, want, "{models}");
    }
}

// go: internal/handlers/dashboard/combos_model_ids_test.go::TestComboModelIDRejection
#[tokio::test]
async fn combo_model_id_rejection_refuses_entries_without_valid_ids() {
    let (_file, state) = test_state();
    for models in [
        json!([{"name":"unroutable"}]),
        json!(["", "cx/gpt-6-sol"]),
        json!([{"fullModel":"   "}]),
        json!([{"provider":"cx"}]),
        json!([{"model":"gpt-6-sol"}]),
        json!([{"provider":1,"model":2}]),
        json!([42]),
        json!([null]),
        json!([["cx/gpt-6-sol"]]),
        json!({"provider":"cx"}),
        json!(""),
        json!("["),
    ] {
        let body = json!({"name":format!("bad-{}",uuid::Uuid::new_v4()),"models":models});
        let (status, _) = call(&state, "POST", "/api/combos", Some(&body.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "accepted {models}");
    }
}

// go: internal/handlers/dashboard/combos_model_ids_test.go::TestComboCreateNormalizesLegacyModelObjects
#[tokio::test]
async fn combo_create_normalizes_legacy_model_objects() {
    let (_file, state) = test_state();
    let (status, _) = call(&state, "POST", "/api/combos", Some(r#"{"id":"legacy-combo","name":"legacy-models","models":[{"fullModel":"ag/gemini-3.8-flash","provider":"ag","model":"other"},{"provider":"cx","model":"gpt-6-sol"},"ag/claude-sonnet-4-6"]}"#)).await;
    assert_eq!(status, StatusCode::OK);
    let row = state.repo.get_combo_by_id("legacy-combo").unwrap().unwrap();
    assert_eq!(
        row.models,
        r#"["ag/gemini-3.8-flash","cx/gpt-6-sol","ag/claude-sonnet-4-6"]"#
    );
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&row.models)
            .unwrap()
            .len(),
        3
    );
}

// go: internal/handlers/dashboard/combos_model_ids_test.go::TestComboWriteRejectsMalformedModels
#[tokio::test]
async fn combo_create_and_update_reject_malformed_models_atomically() {
    let (_file, state) = test_state();
    state
        .repo
        .create_combo(
            "existing",
            "existing",
            None,
            r#"["ag/claude-sonnet-4-6"]"#,
            "",
            "fallback",
        )
        .unwrap();
    for (method, uri, body) in [
        (
            "POST",
            "/api/combos",
            r#"{"id":"bad-one","name":"bad-one","models":[{"name":"unroutable"}]}"#,
        ),
        (
            "POST",
            "/api/combos",
            r#"{"id":"bad-two","name":"bad-two","models":["","cx/gpt-6-sol"]}"#,
        ),
        (
            "POST",
            "/api/combos",
            r#"{"id":"bad-three","name":"bad-three","models":{"provider":"cx"}}"#,
        ),
        (
            "PUT",
            "/api/combos/existing",
            r#"{"models":[{"name":"unroutable"}]}"#,
        ),
        (
            "PUT",
            "/api/combos/existing",
            r#"{"models":"[{\"name\":\"unroutable\"}]"}"#,
        ),
    ] {
        let (status, response) = call(&state, method, uri, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri} {body}");
        assert_eq!(response["error"]["message"], "models must contain valid model IDs", "{method} {uri} {body}: {response}");
    }
    for id in ["bad-one", "bad-two", "bad-three"] {
        assert!(state.repo.get_combo_by_id(id).unwrap().is_none(), "refused create persisted combo {id}");
    }
    assert_eq!(
        state
            .repo
            .get_combo_by_id("existing")
            .unwrap()
            .unwrap()
            .models,
        r#"["ag/claude-sonnet-4-6"]"#
    );
}

// go: internal/handlers/dashboard/combos_model_ids_test.go::TestComboUpdateOmitsModelsKeepsStoredSet
#[tokio::test]
async fn combo_update_without_models_keeps_stored_set() {
    let (_file, state) = test_state();
    state
        .repo
        .create_combo(
            "existing",
            "existing",
            None,
            r#"["ag/claude-sonnet-4-6"]"#,
            "",
            "fallback",
        )
        .unwrap();
    let (status, _) = call(
        &state,
        "PUT",
        "/api/combos/existing",
        Some(r#"{"strategy":"round-robin"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        state
            .repo
            .get_combo_by_id("existing")
            .unwrap()
            .unwrap()
            .models,
        r#"["ag/claude-sonnet-4-6"]"#
    );
}

// go: internal/handlers/dashboard/combos_test.go::TestAutoFreeComboCreateRebuildAndEdit
#[tokio::test]
async fn auto_free_combo_create_edit_delete_and_rebuild() {
    let (_file, state) = test_state();
    seed_connection(&state, "conn-bazaar", "bazaarlink").await;
    let (status, created) = call(&state, "POST", "/api/combos/auto-free", None).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["models"], json!(["bzl/auto:free"]));
    assert_eq!(
        call(
            &state,
            "PUT",
            "/api/combos/auto-free-tier",
            Some(r#"{"name":"Free Saya"}"#)
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        state
            .repo
            .get_combo_by_id("auto-free-tier")
            .unwrap()
            .unwrap()
            .name,
        "Free Saya"
    );
    assert_eq!(
        call(
            &state,
            "PUT",
            "/api/combos/auto-free-tier",
            Some(r#"{"strategy":"round-robin"}"#)
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        state
            .repo
            .get_combo_by_id("auto-free-tier")
            .unwrap()
            .unwrap()
            .models,
        r#"["bzl/auto:free"]"#
    );
    assert_eq!(
        call(&state, "DELETE", "/api/combos/auto-free-tier", None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&state, "POST", "/api/combos/auto-free", None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        state
            .repo
            .get_combo_by_id("auto-free-tier")
            .unwrap()
            .unwrap()
            .name,
        "Auto Free Tier"
    );
}

// go: internal/handlers/dashboard/combos_test.go::TestAutoFreeComboEmptyWithoutConnections
#[tokio::test]
async fn auto_free_combo_requires_connected_free_models() {
    let (_file, state) = test_state();
    assert_eq!(
        call(&state, "POST", "/api/combos/auto-free", None).await.0,
        StatusCode::CONFLICT
    );
    assert!(
        state
            .repo
            .get_combo_by_id("auto-free-tier")
            .unwrap()
            .is_none()
    );
}

// go: internal/handlers/dashboard/combos_family_test.go::TestAutoFamilyCombosEndpoint
#[tokio::test]
async fn auto_family_combo_generates_idempotently() {
    let (_file, state) = test_state();
    seed_connection(&state, "conn-gemini", "gemini").await;
    let (status, first) = call(&state, "POST", "/api/combos/auto-family", None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert!(
        first["created"]
            .as_array()
            .unwrap()
            .iter()
            .any(|family| family == "gemini-flash")
    );
    let row = state
        .repo
        .get_combo_by_id("auto-family-gemini-flash")
        .unwrap()
        .unwrap();
    assert_eq!(row.kind.as_deref(), Some("auto-family"));
    assert!(
        serde_json::from_str::<Vec<String>>(&row.models)
            .unwrap()
            .len()
            >= 2
    );
    let (status, second) = call(&state, "POST", "/api/combos/auto-family", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["count"], second["count"]);
    assert_eq!(
        state
            .repo
            .get_combos_for_dashboard()
            .unwrap()
            .iter()
            .filter(|combo| combo.id == "auto-family-gemini-flash")
            .count(),
        1
    );
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestSmartPreviewDoesNotWrite
#[tokio::test]
async fn smart_preview_does_not_persist_suggested_members() {
    let (_file, state) = test_state();
    state
        .repo
        .create_combo("preview", "preview", None, "[]", "", "fallback")
        .unwrap();
    let before = state.repo.get_combo_by_id("preview").unwrap().unwrap();
    let (status, _) = call(
        &state,
        "POST",
        "/api/combos/preview/smart/preview",
        Some(r#"{"matchRules":[{"id":"rule-1","pattern":"gpt-*","resolved":["openai/gpt-4o"]}]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let after = state.repo.get_combo_by_id("preview").unwrap().unwrap();
    assert_eq!(after.models, before.models);
    assert_eq!(after.match_rules, before.match_rules);
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestInvalidRuleRejectedAndNothingWritten
#[tokio::test]
async fn invalid_smart_rule_is_rejected_without_writing() {
    let (_file, state) = test_state();
    let (status, response) = call(&state, "POST", "/api/combos", Some(r#"{"id":"invalid","name":"invalid","models":[],"matchRules":[{"pattern":"re:^kenari/(unclosed","mode":"regex"}]}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert_eq!(response["code"], "INVALID_REGEX", "{response}");
    assert!(state.repo.get_combo_by_id("invalid").unwrap().is_none());
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestGetCombosCarriesRulesAndAutoMembers
#[tokio::test]
async fn combo_list_includes_rules_and_resolved_members() {
    let (_file, state) = test_state();
    state
        .repo
        .create_combo(
            "rules",
            "rules",
            None,
            r#"["openai/gpt-4o"]"#,
            "",
            "fallback",
        )
        .unwrap();
    state.repo.set_combo_rules("rules", r#"[{"id":"rule-1","pattern":"gpt-*","mode":"glob","effect":"include","enabled":true,"resolved":["openai/gpt-4o"]}]"#).unwrap();
    let (status, rows) = call(&state, "GET", "/api/combos", None).await;
    assert_eq!(status, StatusCode::OK);
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "rules")
        .unwrap();
    assert!(row["matchRules"].as_str().unwrap().contains("rule-1"));
    assert_eq!(row["autoMembers"], json!(["openai/gpt-4o"]));
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestNoRulesMeansNoWork
#[tokio::test]
async fn combo_without_rules_keeps_explicit_members() {
    let (_file, state) = test_state();
    state
        .repo
        .create_combo(
            "plain",
            "plain",
            None,
            r#"["openai/gpt-4o"]"#,
            "",
            "fallback",
        )
        .unwrap();
    let (status, _) = call(&state, "POST", "/api/combos/reconcile", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        state.repo.get_combo_by_id("plain").unwrap().unwrap().models,
        r#"["openai/gpt-4o"]"#
    );
}
