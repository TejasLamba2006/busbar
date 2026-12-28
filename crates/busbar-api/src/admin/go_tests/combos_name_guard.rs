use axum::http::StatusCode;
use serde_json::{Value, json};

use super::super::test_support::test_state;
use crate::ApiState;

const NODE_ID: &str = "openai-compatible-chat-xai";
const COMBO_NAME: &str = "combo-wombo";
const CUSTOM_ID: &str = "agy";
const BARE_ALIAS: &str = "shared-name";

/// Go `seed`: combos "combo-wombo" and "free-tier", alias "shared-name", node "xai" with custom id "agy".
fn seeded() -> (tempfile::NamedTempFile, ApiState) {
    let (file, state) = test_state();
    state.repo.create_combo("c1", COMBO_NAME, None, r#"["oc/space-bunny-free"]"#, "round-robin", "").unwrap();
    state.repo.create_combo("c2", "free-tier", None, r#"["clinepass/deepseek/deepseek-v4-flash"]"#, "fallback", "").unwrap();
    state.repo.set_kv("modelAliases", BARE_ALIAS, r#""openai/gpt-4o""#).unwrap();
    let data = json!({"prefix":"xai","apiType":"chat","baseUrl":"http://xai.local/v1"});
    state.repo.create_provider_node(NODE_ID, Some("openai-compatible"), Some("xai"), data.as_object().unwrap()).unwrap();
    state
        .repo
        .set_kv("customModels", &format!("{NODE_ID}|{CUSTOM_ID}|llm"), &json!({"id":CUSTOM_ID,"providerAlias":NODE_ID,"type":"llm"}).to_string())
        .unwrap();
    (file, state)
}

async fn send(state: &ApiState, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
    super::super::test_support::call(state, method, uri, Some(body)).await
}

fn assert_refused(response: (StatusCode, Value), code: &str) {
    assert_eq!(response.0, StatusCode::CONFLICT, "{}", response.1);
    assert_eq!(response.1["code"], code, "{}", response.1);
}

// go: internal/handlers/dashboard/name_guard_test.go::TestGuardNameCollision
#[tokio::test]
async fn name_guard_collision_matrix_matches_go() {
    // a custom model id matching a combo is accepted
    let (_file, state) = seeded();
    let key = format!("{NODE_ID}|{COMBO_NAME}|llm");
    let (status, body) = send(&state, "POST", "/api/models/custom", &json!({"providerAlias":NODE_ID,"id":COMBO_NAME,"type":"llm"}).to_string()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["key"], key.as_str());
    assert!(state.repo.get_kv_scope("customModels").unwrap().contains_key(&key));

    // a custom model id matching a model alias is accepted, and the alias survives
    let (_file, state) = seeded();
    let key = format!("{NODE_ID}|{BARE_ALIAS}|llm");
    let (status, body) = send(&state, "POST", "/api/models/custom", &json!({"providerAlias":NODE_ID,"id":BARE_ALIAS,"type":"llm"}).to_string()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["key"], key.as_str());
    assert!(state.repo.get_kv_scope("customModels").unwrap().contains_key(&key));
    assert!(!state.repo.get_model_alias(BARE_ALIAS).unwrap().is_empty(), "the alias must survive the write");

    // a combo name matching a custom model id is accepted
    let (_file, state) = seeded();
    let (status, body) = send(&state, "POST", "/api/combos", &json!({"id":"c3","name":CUSTOM_ID,"models":["oc/space-bunny-free"]}).to_string()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(state.repo.get_combo_by_name(CUSTOM_ID).unwrap().is_some(), "combo was not created");

    // a model alias matching a custom model id is accepted
    let (_file, state) = seeded();
    let (status, body) = send(&state, "PUT", "/api/models/alias", &json!({"model":"openai/gpt-4o","alias":CUSTOM_ID}).to_string()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(state.repo.get_model_alias(CUSTOM_ID).unwrap(), "openai/gpt-4o");

    // a model alias matching a combo is refused
    let (_file, state) = seeded();
    assert_refused(send(&state, "PUT", "/api/models/alias", &json!({"model":"openai/gpt-4o","alias":COMBO_NAME}).to_string()).await, "COMBO_NAME_CONFLICT");
    assert!(state.repo.get_model_alias(COMBO_NAME).unwrap().is_empty(), "refused alias was still written");

    // a combo name matching a model alias is refused
    let (_file, state) = seeded();
    assert_refused(send(&state, "POST", "/api/combos", &json!({"id":"c3","name":BARE_ALIAS,"models":["oc/space-bunny-free"]}).to_string()).await, "MODEL_ALIAS_CONFLICT");
    assert!(state.repo.get_combo_by_name(BARE_ALIAS).unwrap().is_none(), "refused combo was still created");

    // renaming a combo into an alias name is refused and leaves the row alone
    let (_file, state) = seeded();
    assert_refused(send(&state, "PUT", "/api/combos/c1", &json!({"name":BARE_ALIAS,"models":["oc/space-bunny-free"]}).to_string()).await, "MODEL_ALIAS_CONFLICT");
    assert_eq!(state.repo.get_combo_by_id("c1").unwrap().unwrap().name, COMBO_NAME, "a refused rename must not apply");

    // free names are unaffected
    let (_file, state) = seeded();
    for (name, method, target, body) in [
        ("custom model with an unused id", "POST", "/api/models/custom", json!({"providerAlias":NODE_ID,"id":"glm-5.3","type":"llm"})),
        ("alias with an unused name", "PUT", "/api/models/alias", json!({"model":"openai/gpt-4o","alias":"fast-model"})),
        ("combo with an unused name", "POST", "/api/combos", json!({"id":"c4","name":"smart-combo","models":["clinepass/deepseek/deepseek-v4-flash"]})),
        ("combo update that keeps its name", "PUT", "/api/combos/c1", json!({"name":COMBO_NAME,"models":["oc/space-bunny-free"]})),
        ("combo differing only in case", "POST", "/api/combos", json!({"id":"c5","name":format!("{COMBO_NAME}-V2"),"models":["oc/space-bunny-free"]})),
    ] {
        let (status, response) = send(&state, method, target, &body.to_string()).await;
        assert_eq!(status, StatusCode::OK, "{name}: {response}");
    }
}

async fn create_combo(state: &ApiState, name: &str) -> (StatusCode, Value) {
    let body = json!({"name":name,"models":["openai/gpt-4o"]}).to_string();
    super::super::test_support::call(state, "POST", "/api/combos", Some(&body)).await
}

#[tokio::test]
async fn combo_name_matching_existing_alias_is_refused() {
    let (_file, state) = test_state();
    state
        .repo
        .set_kv(
            "modelAliases",
            "shared-name",
            &json!("openai/gpt-4o").to_string(),
        )
        .unwrap();
    let (status, body) = create_combo(&state, "shared-name").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "MODEL_ALIAS_CONFLICT");
    assert!(
        state
            .repo
            .get_combo_by_name("shared-name")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn combo_rename_matching_existing_alias_preserves_original_name() {
    let (_file, state) = test_state();
    let (status, created) = create_combo(&state, "original-name").await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    state
        .repo
        .set_kv(
            "modelAliases",
            "shared-name",
            &json!("openai/gpt-4o").to_string(),
        )
        .unwrap();
    let (status, body) = super::super::test_support::call(
        &state,
        "PUT",
        &format!("/api/combos/{id}"),
        Some(&json!({"name":"shared-name"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "MODEL_ALIAS_CONFLICT");
    assert_eq!(
        state.repo.get_combo_by_id(id).unwrap().unwrap().name,
        "original-name"
    );
}
