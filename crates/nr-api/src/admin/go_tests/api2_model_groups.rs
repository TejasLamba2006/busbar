use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::super::test_support::{call, test_state};

async fn open_state() -> (tempfile::NamedTempFile, crate::ApiState) {
    let (file, state) = test_state();
    state
        .repo
        .update_settings_raw(json!({"requireLogin": false}).as_object().unwrap())
        .unwrap();
    (file, state)
}

async fn key(state: &crate::ApiState) -> String {
    let (status, body) = call(state, "POST", "/api/keys", Some(r#"{"name":"group-test"}"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["id"].as_str().unwrap().to_owned()
}

async fn send(state: &crate::ApiState, request: Request<Body>) -> (StatusCode, Value) {
    let response = crate::routes()
        .dashboard
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

// go: internal/handlers/dashboard/apikeys_modelgroups_test.go::TestModelGroupsCRUDRoutes
#[tokio::test]
async fn api2_model_groups_crud_routes() {
    let (_file, state) = open_state().await;
    let request = Request::builder()
        .method("PUT")
        .uri("/api/model-groups/beta")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"models":["gpt-4o","anthropic/*"]}).to_string(),
        ))
        .unwrap();
    assert_eq!(send(&state, request).await.0, StatusCode::OK);
    let (status, body) = call(&state, "GET", "/api/model-groups", None).await;
    assert_eq!(status, StatusCode::OK);
    let mut models: Vec<String> =
        serde_json::from_value(body["groups"][0]["models"].clone()).unwrap();
    models.sort();
    assert_eq!(models, ["anthropic/*", "gpt-4o"]);
    let update = Request::builder()
        .method("PUT")
        .uri("/api/model-groups/beta")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"models":["gpt-4o-mini"]}"#))
        .unwrap();
    assert_eq!(send(&state, update).await.0, StatusCode::OK);
    let (_, body) = call(&state, "GET", "/api/model-groups", None).await;
    assert_eq!(body["groups"].as_array().unwrap().len(), 1);
    assert_eq!(body["groups"][0]["models"], json!(["gpt-4o-mini"]));
    let delete = Request::builder()
        .method("DELETE")
        .uri("/api/model-groups/beta")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&state, delete).await.0, StatusCode::OK);
    assert_eq!(
        call(&state, "GET", "/api/model-groups", None).await.1["groups"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let bad_name = Request::builder()
        .method("PUT")
        .uri("/api/model-groups/a,b")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"models":["gpt-4o"]}"#))
        .unwrap();
    assert_eq!(send(&state, bad_name).await.0, StatusCode::BAD_REQUEST);
    let bad_member = Request::builder()
        .method("PUT")
        .uri("/api/model-groups/beta")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"models":["a,b"]}"#))
        .unwrap();
    assert_eq!(send(&state, bad_member).await.0, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/dashboard/apikeys_modelgroups_test.go::TestKeyEditorAcceptsGroupRefs
#[tokio::test]
async fn api2_key_editor_accepts_group_refs() {
    let (_file, state) = open_state().await;
    state
        .repo
        .set_model_access_group("beta", &["gpt-4o".into()])
        .unwrap();
    let id = key(&state).await;
    let (status, body) = call(
        &state,
        "PUT",
        &format!("/api/keys/{id}/models"),
        Some(r#"{"models":["group:beta","claude-*"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&state, "GET", &format!("/api/keys/{id}/models"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["models"], json!(["claude-*", "gpt-4o"]));
    let access = json!({"access":{"restricted":true,"allow":["group:beta"]}});
    let (status, body) = call(
        &state,
        "PUT",
        &format!("/api/keys/{id}"),
        Some(&access.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&state, "GET", &format!("/api/keys/{id}/models"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["access"]["restricted"], true);
    assert_eq!(body["access"]["allow"], json!(["gpt-4o"]));
}

async fn backup_call(
    state: &crate::ApiState,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(nr_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref());
    let body = match body {
        Some(body) => {
            request = request.header("content-type", "application/json");
            Body::from(body.to_owned())
        }
        None => Body::empty(),
    };
    let response = crate::routes()
        .dashboard
        .with_state(state.clone())
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn seed_key(state: &crate::ApiState) {
    state
        .repo
        .create_api_key(nr_db::repo::CreateApiKeyParams {
            id: "key-live".into(),
            key: "sentinel-not-a-secret".into(),
            name: Some("live".into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .unwrap();
}

// go: internal/handlers/dashboard/apikeys_modelgroups_test.go::TestModelGroupsBackupRoundTrip
#[tokio::test]
async fn api2_model_groups_backup_round_trip() {
    let (_file, state) = open_state().await;
    state
        .repo
        .set_model_access_group("beta", &["gpt-4o".into(), "anthropic/*".into()])
        .unwrap();
    seed_key(&state).await;
    state
        .repo
        .set_allowed_models("key-live", &["group:beta".into()])
        .unwrap();
    let (status, exported) = backup_call(&state, "GET", "/api/settings/database", None).await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    assert_eq!(exported["modelGroups"].as_array().unwrap().len(), 1);
    let (status, restored) = backup_call(
        &state,
        "POST",
        "/api/settings/database",
        Some(&exported.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    let groups = state.repo.get_model_access_groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].name, "beta");
    let mut models = groups[0].models.clone();
    models.sort();
    assert_eq!(models, ["anthropic/*", "gpt-4o"]);
    assert!(groups[0].created_at.timestamp() > 0);
    assert!(groups[0].updated_at.timestamp() > 0);
    let mut allowed = state.repo.get_allowed_models("key-live").unwrap();
    allowed.sort();
    assert_eq!(allowed, ["anthropic/*", "gpt-4o"]);
}

#[tokio::test]
async fn database_backup_access_keeps_deny_all_and_glob_keys_restricted() {
    let (_file, state) = open_state().await;
    for (id, models) in [
        ("key-deny", vec!["!*".to_owned()]),
        ("key-glob", vec!["*/gpt-*".to_owned()]),
    ] {
        state
            .repo
            .create_api_key(nr_db::repo::CreateApiKeyParams {
                id: id.into(),
                key: format!("secret-{id}"),
                name: Some(id.into()),
                machine_id: None,
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .unwrap();
        state.repo.set_allowed_models(id, &models).unwrap();
    }
    let (status, exported) = backup_call(&state, "GET", "/api/settings/database", None).await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    for key in exported["apiKeys"].as_array().unwrap() {
        assert_eq!(key["access"]["restricted"], true);
        assert_eq!(key["access"]["allow"], json!([]));
    }
    let (status, body) = backup_call(
        &state,
        "POST",
        "/api/settings/database",
        Some(&exported.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(state.repo.get_allowed_models("key-deny").unwrap(), ["!*"]);
    assert_eq!(state.repo.get_allowed_models("key-glob").unwrap(), ["*/gpt-*"]);
}

// go: internal/handlers/dashboard/apikeys_modelgroups_test.go::TestModelGroupsLegacyScopedBackupLeavesGroupsAlone
#[tokio::test]
async fn api2_model_groups_legacy_scoped_backup_leaves_groups_alone() {
    let (_file, state) = open_state().await;
    state
        .repo
        .set_model_access_group("beta", &["gpt-4o".into()])
        .unwrap();
    let legacy = json!({"scope":{"sections":["apiKeys"]},"apiKeys":[]});
    let (status, body) = backup_call(
        &state,
        "POST",
        "/api/settings/database",
        Some(&legacy.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let groups = state.repo.get_model_access_groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].name, "beta");
    assert_eq!(groups[0].models, vec!["gpt-4o"]);
}
