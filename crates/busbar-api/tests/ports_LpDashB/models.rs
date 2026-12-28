use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::support::state;

async fn call(state: &busbar_api::ApiState, method: &str, uri: &str, body: Option<&str>) -> (StatusCode, Value) {
    let response = crate::support::call(state, method, uri, body).await;
    (response.status, response.json())
}

// go: internal/handlers/dashboard/model_id_test.go::TestInvalidModelIDReason
#[tokio::test]
async fn custom_model_id_validation_matches_dashboard_contract() {
    let (_file, state) = state();
    for (valid, id) in [
        (true, "glm-5.3"), (true, "claude-opus-4-5"), (true, "muse-spark-1:free"),
        (true, "gpt-5.2:free"), (true, "model1:free"), (true, "gpt-5.2-turbo"),
        (true, "deepseek/deepseek-v4-1-flash"), (true, "nara/glm-5.3"),
        (true, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        (false, ""), (false, "model1 model2:free model3-ext"), (false, "model1,model2:free,model3-ext"),
        (false, "model1;model2:free;model3-ext"), (false, "model1\tmodel2"), (false, "model1\nmodel2"),
        (false, "/glm-5.3"), (false, "glm-5.3/"), (false, "glm//5.3"), (false, "/"),
        (false, "glm|5"), (false, "glm\"5"), (false, "glm<5"), (false, "glm`5"),
        (false, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
    ] {
        let (status, body) = call(&state, "POST", "/api/models/custom", Some(&json!({"providerAlias":"nara","id":id}).to_string())).await;
        assert_eq!(status == StatusCode::OK, valid, "{id}: {body}");
        assert_eq!(body["code"] == "INVALID_ID", !valid, "{id}: {body}");
    }
}

// go: internal/handlers/dashboard/models_bulk_test.go::TestSaveCustomModelsBatch_AddsNewIdsAndReportsTheRest
#[tokio::test]
async fn custom_model_batch_adds_and_reports_skips_without_overwrite() {
    let (_file, state) = state();
    state.repo.set_kv("customModels", "nara|glm-4.7|llm", r#"{"providerAlias":"nara","id":"glm-4.7","type":"llm","name":"GLM 4.7","contextWindow":128000}"#).unwrap();
    let body = json!({"providerAlias":"nara","models":[{"id":"glm-5.3","vision":true,"reasoning":true,"contextWindow":200000,"maxOutput":8192},"glm-4.7",{"id":"glm-5.3"}]});
    let (status, response) = call(&state, "POST", "/api/models/custom", Some(&body.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["status"], "ok");
    assert_eq!(response["added"], json!(["glm-5.3"]));
    assert_eq!(response["skipped"].as_array().unwrap().iter().map(|x| x["code"].as_str().unwrap()).collect::<Vec<_>>(), ["ALREADY_EXISTS", "DUPLICATE_IN_BATCH"]);
    let rows = state.repo.get_kv_scope("customModels").unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows["nara|glm-4.7|llm"].contains("GLM 4.7"));
    let saved: Value = serde_json::from_str(&rows["nara|glm-5.3|llm"]).unwrap();
    assert_eq!(saved["contextWindow"], 200000);
    assert_eq!(saved["maxOutput"], 8192);
    assert_eq!(saved["caps"], json!({"vision":true,"reasoning":true}));
}

// go: internal/handlers/dashboard/models_bulk_test.go::TestSaveCustomModelsBatch_MatchesTheSingleSaveOnCustomIds
#[tokio::test]
async fn custom_batch_and_single_save_accept_prefixed_ids_matching_combo_names() {
    let (_file, state) = state();
    state.repo.create_combo("combo-wombo", "combo-wombo", Some("llm"), r#"["nara/glm-5.3"]"#, "fallback", "").unwrap();
    let (status, response) = call(&state, "POST", "/api/models/custom", Some(r#"{"providerAlias":"nara","models":["combo-wombo","glm-5.3"]}"#)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["skipped"], json!([]));
    assert_eq!(response["added"].as_array().unwrap().len(), 2);
    let (status, body) = call(&state, "POST", "/api/models/custom", Some(r#"{"providerAlias":"nara","id":"combo-wombo","type":"llm"}"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// go: internal/handlers/dashboard/models_bulk_test.go::TestSaveCustomModelsBatch_ReportsARepeatInsideOnePaste
#[tokio::test]
async fn custom_batch_reports_repeated_id_once() {
    let (_file, state) = state();
    let (status, response) = call(&state, "POST", "/api/models/custom", Some(r#"{"providerAlias":"nara","models":["glm-5.3","glm-5.3"]}"#)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["added"], json!(["glm-5.3"]));
    assert_eq!(response["skipped"][0]["code"], "DUPLICATE_IN_BATCH");
}

// go: internal/handlers/dashboard/models_bulk_test.go::TestSaveCustomModelsBatch_RejectsMalformedBodies
#[tokio::test]
async fn custom_batch_rejects_malformed_body_shapes() {
    let (_file, state) = state();
    for body in [r#"{"providerAlias":"nara","models":"glm-5.3"}"#, r#"{"providerAlias":"nara","models":[42]}"#, r#"{"models":["glm-5.3"]}"#, r#"{"providerAlias":"  ","models":["glm-5.3"]}"#] {
        let (status, _) = call(&state, "POST", "/api/models/custom", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}

// go: internal/handlers/dashboard/models_bulk_test.go::TestSaveCustomModel_SingleBodyStillWorks
#[tokio::test]
async fn custom_model_single_save_still_accepts_both_body_forms() {
    let (_file, state) = state();
    for body in [r#"{"key":"nara|glm-5.3|llm","value":{"providerAlias":"nara","id":"glm-5.3","type":"llm","name":"glm-5.3"}}"#, r#"{"providerAlias":"nara","id":"glm-4.7","type":"llm"}"#] {
        let (status, response) = call(&state, "POST", "/api/models/custom", Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }
    assert_eq!(state.repo.get_kv_scope("customModels").unwrap().len(), 2);
}

// go: internal/handlers/dashboard/models_bulk_delete_test.go::TestHandleDeleteProviderModels_RemovesOnlyThatNodesRows
#[tokio::test]
async fn delete_provider_models_removes_only_its_rows_and_aliases() {
    let (_file, state) = state();
    let node = "openai-compatible-chat-nara";
    let other = "openai-compatible-chat-other";
    for (key, value) in [
        (format!("{node}|alpha|llm"), format!(r#"{{"id":"alpha","providerAlias":"{node}","type":"llm"}}"#)),
        ("beta".into(), format!(r#"{{"id":"beta","providerAlias":"{node}","type":"llm"}}"#)),
        (format!("{other}|gamma|llm"), format!(r#"{{"id":"gamma","providerAlias":"{other}","type":"llm"}}"#)),
        ("orphan-row".into(), r#"{"id":"orphan-row","type":"llm"}"#.into()),
    ] { state.repo.set_kv("customModels", &key, &value).unwrap(); }
    state.repo.set_kv("modelAliases", "nara-fast", &json!(format!("{node}/alpha")).to_string()).unwrap();
    state.repo.set_kv("modelAliases", "other-fast", &json!(format!("{other}/gamma")).to_string()).unwrap();
    let (status, body) = call(&state, "DELETE", &format!("/api/providers/{node}/models"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], node);
    assert_eq!(body["count"], 3);
    assert_eq!(body["removedModels"].as_array().unwrap().len(), 2);
    assert_eq!(body["removedAliases"], json!(["nara-fast"]));
    let remaining = state.repo.get_kv_scope("customModels").unwrap();
    assert_eq!(remaining.len(), 2);
    assert!(remaining.contains_key(&format!("{other}|gamma|llm")) && remaining.contains_key("orphan-row"));
    let aliases = state.repo.get_model_aliases().unwrap();
    assert!(!aliases.contains_key("nara-fast"), "alias of the swept node survived: {aliases:?}");
    assert!(aliases.contains_key("other-fast"), "alias belonging to another node was removed: {aliases:?}");
    let disabled: Vec<String> = serde_json::from_str(&state.repo.get_kv("disabledModels", node).unwrap()).unwrap();
    assert!(disabled.contains(&"alpha".into()) && disabled.contains(&"beta".into()));
}

// go: internal/handlers/dashboard/models_bulk_delete_test.go::TestHandleDeleteProviderModels_SecondSweepIsEmpty
#[tokio::test]
async fn deleting_empty_provider_models_twice_succeeds() {
    let (_file, state) = state();
    for _ in 0..2 {
        let (status, _) = call(&state, "DELETE", "/api/providers/openai-compatible-chat-empty/models", None).await;
        assert_eq!(status, StatusCode::OK);
    }
}

// go: internal/handlers/dashboard/models_extra_body_test.go::TestSaveCustomModelExtraBodyValidation
#[tokio::test]
async fn custom_model_extra_body_validation_matches_go() {
    let key = "openrouter|vendor/m:free|llm";
    let wrap = |extra: &str| format!(r#"{{"key":"{key}","value":{{"providerAlias":"openrouter","id":"vendor/m:free","type":"llm","extraBody":{extra}}}}}"#);
    let as_string_value = |inner: &str| json!({"key": key, "value": inner}).to_string();
    let oversize = format!(r#"{{"x":"{}"}}"#, "a".repeat(9000));
    let mut rows: Vec<(String, StatusCode, Option<&str>)> = vec![
        (wrap(r#"{"temperature":0.7,"reasoning":{"effort":"high"}}"#), StatusCode::OK, Some(r#"{"temperature":0.7,"reasoning":{"effort":"high"}}"#)),
        (as_string_value(r#"{"id":"vendor/m:free","extraBody":{"top_k":3}}"#), StatusCode::OK, Some(r#"{"top_k":3}"#)),
        (wrap("null"), StatusCode::OK, None),
        (wrap(r#""""#), StatusCode::OK, None),
        (wrap("[1,2]"), StatusCode::BAD_REQUEST, None),
        (wrap(r#""x""#), StatusCode::BAD_REQUEST, None),
        (wrap(&oversize), StatusCode::BAD_REQUEST, None),
        (wrap(r#"{"seed":12345678901234567}"#), StatusCode::OK, Some(r#"{"seed":12345678901234567}"#)),
        (as_string_value(r#"{"id":"vendor/m:free","extraBody":{"seed":12345678901234567}}"#), StatusCode::OK, Some(r#"{"seed":12345678901234567}"#)),
        (r#"{"key":"or|vendor/m:free|llm","value":{"providerAlias":"or","id":"vendor/m:free","extraBody":{"top_k":1}}}"#.into(), StatusCode::OK, Some(r#"{"top_k":1}"#)),
        (r#"{"key":"openai|vendor/m:free|llm","value":{"providerAlias":"openai","id":"vendor/m:free","extraBody":{"top_k":1}}}"#.into(), StatusCode::BAD_REQUEST, None),
        (r#"{"key":"opencode|vendor/m:free|llm","value":{"id":"vendor/m:free","extraBody":{"top_k":1}}}"#.into(), StatusCode::BAD_REQUEST, None),
        (r#"{"key":"openai|vendor/m:free|llm","value":{"providerAlias":"openai","id":"vendor/m:free","extraBody":null}}"#.into(), StatusCode::OK, None),
    ];
    for denied in ["provider", "plugins", "model", "messages", "stream", "tools", "max_tokens", "Temperature", "STREAM"] {
        rows.push((wrap(&format!(r#"{{"{denied}":1}}"#)), StatusCode::BAD_REQUEST, None));
    }
    for extra in [
        r#"{"temperature":"hot"}"#,
        r#"{"reasoning":{"foo":1}}"#,
        r#"{"reasoning":{"max_tokens":5,"effort":"low"}}"#,
        r#"{"reasoning":{"max_tokens":5},"reasoning_effort":"low"}"#,
    ] {
        rows.push((wrap(extra), StatusCode::BAD_REQUEST, None));
    }
    for (request, want_status, want_extra) in rows {
        let (_file, state) = state();
        let (status, response) = call(&state, "POST", "/api/models/custom", Some(&request)).await;
        assert_eq!(status, want_status, "{}: {response}", &request[..request.len().min(200)]);
        if want_status != StatusCode::OK {
            assert_eq!(response["code"], "INVALID_EXTRA_BODY", "{response}");
            assert!(state.repo.get_kv_scope("customModels").unwrap().is_empty());
            continue;
        }
        let rows = state.repo.get_custom_models().unwrap();
        assert_eq!(rows.len(), 1);
        let want = want_extra.map(|raw| serde_json::from_str::<Value>(raw).unwrap());
        assert_eq!(rows[0].extra_body, want, "{}", &request[..request.len().min(200)]);
    }
}
