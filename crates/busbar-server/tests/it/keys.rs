use crate::common::*;
use serde_json::{Value, json};

async fn list_api_keys(env: &Env) -> Vec<Value> {
    let res = env.get("/api/keys").await;
    res.assert_status(200);
    res.json()
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("keys list: {}", res.trunc()))
}

fn require_by_id<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("{id} is not in the list {rows:?}"))
}

// go: internal/integration/keys_test.go::TestApiKeyLifecycle
#[tokio::test]
async fn api_key_lifecycle() {
    let env = Env::new();
    let created = env.post("/api/keys", &json!({"name": "CI Key"})).await;
    created.assert_status(200);
    let body = created.json();
    let key = body["key"].as_str().unwrap_or_default().to_owned();
    assert!(
        key.starts_with("sk-"),
        "want a generated sk- secret returned once, got {key:?}"
    );
    let id = body["id"].as_str().unwrap_or_default().to_owned();

    // the new key authenticates the engine
    env.req(axum::http::Method::GET, "/v1/models")
        .api_key(&key)
        .send()
        .await
        .assert_status(200);
    assert_eq!(
        require_by_id(&list_api_keys(&env).await, &id)["name"],
        "CI Key"
    );

    // deactivating revokes it
    env.put(
        &format!("/api/keys/{id}/toggle"),
        &json!({"isActive": false}),
    )
    .await
    .assert_status(200);
    assert_eq!(
        require_by_id(&list_api_keys(&env).await, &id)["isActive"],
        0
    );
    env.req(axum::http::Method::GET, "/v1/models")
        .api_key(&key)
        .send()
        .await
        .assert_status(401);

    // deleting revokes it
    env.repo
        .set_api_key_status(&id, true)
        .expect("reactivate key");
    env.delete(&format!("/api/keys/{id}"))
        .await
        .assert_status(200);
    env.req(axum::http::Method::GET, "/v1/models")
        .api_key(&key)
        .send()
        .await
        .assert_status(401);
}

// go: internal/integration/keys_test.go::TestApiKeysAreMaskedForApiKeyCallers
#[tokio::test]
async fn api_keys_are_masked_for_api_key_callers() {
    let env = Env::new();
    env.patch_settings(json!({"requireLogin": true}));
    env.repo
        .create_api_key(busbar_db::repo::CreateApiKeyParams {
            id: "other-key".into(),
            key: "sk-other-secret-value".into(),
            name: Some("Other".into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("seed second key");
    require_by_id(&list_api_keys(&env).await, "other-key");

    let res = env
        .req(axum::http::Method::GET, "/api/keys")
        .api_key("sk-other-secret-value")
        .send()
        .await;
    res.assert_status(401);
    assert!(
        !res.text().contains("sk-other-secret-value"),
        "leaked a full key: {}",
        res.trunc()
    );

    let privileged = env
        .req(axum::http::Method::GET, "/api/keys")
        .no_auth()
        .header("x-9r-cli-token", &env.state.auth.cli_token)
        .send()
        .await;
    assert!(
        privileged.text().contains("sk-other-secret-value"),
        "CLI-token caller must see the full key: {}",
        privileged.trunc()
    );
}

// go: internal/integration/keys_test.go::TestComboLifecycleThroughTheDashboard
#[tokio::test]
async fn combo_lifecycle_through_the_dashboard() {
    let env = Env::new();
    async fn list(env: &Env) -> Vec<Value> {
        let res = env.get("/api/combos").await;
        res.assert_status(200);
        res.json().as_array().cloned().unwrap_or_default()
    }
    // create requires a name
    env.post(
        "/api/combos",
        &json!({"models": ["deepseek/deepseek-chat"]}),
    )
    .await
    .assert_status(400);

    let created = env
        .post(
            "/api/combos",
            &json!({"name": "dashboard-combo", "kind": "llm", "models": ["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"]}),
        )
        .await;
    created.assert_status(200);
    let id = created.json()["id"].as_str().unwrap_or_default().to_owned();

    // it is listed with its members
    let rows = list(&env).await;
    let models = require_by_id(&rows, &id)["models"].to_string();
    assert!(models.contains("deepseek/deepseek-chat"), "{models}");
    assert!(models.contains("groq/llama-3.3-70b-versatile"), "{models}");

    // update replaces the member list
    env.put(
        &format!("/api/combos/{id}"),
        &json!({"name": "dashboard-combo", "kind": "llm", "models": ["groq/llama-3.3-70b-versatile"]}),
    )
    .await
    .assert_status(200);
    let rows = list(&env).await;
    assert!(
        !require_by_id(&rows, &id)["models"]
            .to_string()
            .contains("deepseek/")
    );

    // delete removes it
    env.delete(&format!("/api/combos/{id}"))
        .await
        .assert_status(200);
    assert!(
        !list(&env).await.iter().any(|row| row["id"] == id.as_str()),
        "combo still listed after DELETE"
    );
}

// go: internal/integration/keys_rotate_test.go::TestRotateApiKeyReplacesSecret
#[tokio::test]
async fn rotate_api_key_replaces_secret() {
    let env = Env::new();
    let (id, old_key) = env.create_key("rotate me").await;
    let res = env
        .req(axum::http::Method::POST, &format!("/api/keys/{id}/rotate"))
        .send()
        .await;
    res.assert_status(200);
    let new_key = res.json()["key"].as_str().unwrap_or_default().to_owned();
    assert!(!new_key.is_empty(), "rotate returned no plaintext key");
    assert_ne!(new_key, old_key, "rotate returned the same secret");
    env.req(axum::http::Method::GET, "/v1/models")
        .api_key(&new_key)
        .send()
        .await
        .assert_status(200);
    let old = env
        .req(axum::http::Method::GET, "/v1/models")
        .api_key(&old_key)
        .send()
        .await;
    assert_ne!(old.status, 200, "rotated-out key still authenticates");
}

// go: internal/integration/keys_rotate_test.go::TestRotateApiKeyKeepsPolicy
#[tokio::test]
async fn rotate_api_key_keeps_policy() {
    let env = Env::new();
    let (id, _) = env.create_key("policy survives rotation").await;
    env.put(&format!("/api/keys/{id}"), &json!({"rateLimitRpm": 7}))
        .await
        .assert_status(200);
    env.req(axum::http::Method::POST, &format!("/api/keys/{id}/rotate"))
        .send()
        .await
        .assert_status(200);
    let res = env.get("/api/keys").await;
    res.assert_status(200);
    assert!(
        res.text().contains(r#""rateLimitRpm":7"#),
        "rotation cleared the key's policy: {}",
        res.trunc()
    );
}

// go: internal/integration/keys_rotate_test.go::TestRotateUnknownKeyIsNotFound
#[tokio::test]
async fn rotate_unknown_key_is_not_found() {
    let env = Env::new();
    env.req(axum::http::Method::POST, "/api/keys/does-not-exist/rotate")
        .send()
        .await
        .assert_status(404);
}

// go: internal/integration/keys_batch_test.go::TestCreateApiKeyBatchPersistsPerKey
#[tokio::test]
async fn create_api_key_batch_persists_per_key() {
    let env = Env::new();
    let lines = [("office", "m-abc-123"), ("laptop", ""), ("", "m-def-456")];
    let mut created = Vec::new();
    for (name, machine) in lines {
        let res = env
            .post("/api/keys", &json!({"name": name, "machineId": machine}))
            .await;
        res.assert_status(200);
        let out = res.json();
        let id = out["id"].as_str().unwrap_or_default().to_owned();
        let key = out["key"].as_str().unwrap_or_default().to_owned();
        assert!(
            !id.is_empty() && !key.is_empty(),
            "create returned id={id:?} key={key:?}"
        );
        created.push((id, key, name, machine));
    }
    for (_, key, name, machine) in &created {
        let got = env
            .req(axum::http::Method::GET, "/v1/models")
            .api_key(key)
            .send()
            .await;
        assert_eq!(got.status, 200, "key for {name:?} (machineId {machine:?})");
    }
    let keys = env.repo.get_api_keys().expect("GetApiKeys");
    for (id, _, name, machine) in &created {
        let row = keys
            .iter()
            .find(|row| &row.id == id)
            .unwrap_or_else(|| panic!("key {id} is not in the list"));
        assert_eq!(
            row.name.as_deref().unwrap_or_default(),
            *name,
            "key {id} name"
        );
        assert_eq!(
            row.machine_id.as_deref().unwrap_or_default(),
            *machine,
            "key {id} machineId"
        );
    }
}
