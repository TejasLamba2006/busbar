use super::super::test_support::{call, test_state};
use axum::http::StatusCode;
use serde_json::json;

async fn open_state() -> (tempfile::NamedTempFile, crate::ApiState) {
    let (file, state) = test_state();
    state
        .repo
        .update_settings_raw(json!({"requireLogin": false}).as_object().unwrap())
        .unwrap();
    (file, state)
}

// go: internal/handlers/dashboard/dashboard_test.go::TestConnectionsEndpoints
#[tokio::test]
async fn api2_dashboard_connections_endpoints() {
    let (_file, state) = open_state().await;
    let (status, initial) = call(&state, "GET", "/api/connections", None).await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial.as_array().unwrap().len(), 0);

    let create = json!({"id":"conn-1","provider":"openai","authType":"apikey","name":"OpenAI Primary","apiKey":"sk-test-123","data":{"custom":"value"}});
    let (status, body) = call(
        &state,
        "POST",
        "/api/connections",
        Some(&create.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, conns) = call(&state, "GET", "/api/connections", None).await;
    assert_eq!(status, StatusCode::OK, "{conns}");
    assert_eq!(conns.as_array().unwrap().len(), 1);
    assert_eq!(conns[0]["id"], "conn-1");
    assert_eq!(conns[0]["provider"], "openai");
    assert!(conns[0].get("data").is_none(), "{conns}");
    let text = conns.to_string();
    for secret in [
        "sk-test-123",
        "\"accessToken\"",
        "\"refreshToken\"",
        "\"authToken\"",
        "\"apiKey\"",
        "value",
    ] {
        assert!(
            !text.contains(secret),
            "connections leaked {secret}: {text}"
        );
    }
    let (status, keys) = call(&state, "GET", "/api/keys", None).await;
    assert_eq!(status, StatusCode::OK, "{keys}");
    for key in keys.as_array().unwrap() {
        let value = key["key"].as_str().unwrap_or_default();
        assert!(
            value.is_empty() || value.contains('…') || value.len() <= 16,
            "unmasked key: {value}"
        );
    }
    let (status, body) = call(
        &state,
        "PUT",
        "/api/connections/conn-1",
        Some(r#"{"isActive":false}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        state
            .repo
            .get_provider_connection_by_id("conn-1")
            .unwrap()
            .unwrap()
            .is_active,
        0
    );
    let update =
        json!({"name":"OpenAI Renamed","priority":5,"isActive":true,"data":"{\"new\":\"data\"}"});
    let (status, body) = call(
        &state,
        "PUT",
        "/api/connections/conn-1",
        Some(&update.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let connection = state
        .repo
        .get_provider_connection_by_id("conn-1")
        .unwrap()
        .unwrap();
    assert_eq!(connection.name.as_deref(), Some("OpenAI Renamed"));
    assert_eq!(connection.priority, Some(5));
    assert_eq!(connection.is_active, 1);
    let (status, body) = call(&state, "DELETE", "/api/connections/conn-1", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        state
            .repo
            .get_provider_connection_by_id("conn-1")
            .unwrap()
            .is_none()
    );
}

// go: internal/handlers/dashboard/dashboard_test.go::TestCombosEndpoints
#[tokio::test]
async fn api2_dashboard_combos_endpoints() {
    let (_file, state) = open_state().await;
    let (status, initial) = call(&state, "GET", "/api/combos", None).await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial.as_array().unwrap().len(), 0);
    let create = json!({"id":"combo-1","name":"fast-route","kind":"chat","models":["openai/gpt-4o-mini","anthropic/claude-3-haiku"],"strategy":"fallback"});
    let (status, body) = call(&state, "POST", "/api/combos", Some(&create.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, combos) = call(&state, "GET", "/api/combos", None).await;
    assert_eq!(status, StatusCode::OK, "{combos}");
    assert_eq!(combos.as_array().unwrap().len(), 1);
    assert_eq!(combos[0]["name"], "fast-route");
    let update = json!({"name":"fast-route-v2","strategy":"round-robin"});
    let (status, body) = call(
        &state,
        "PUT",
        "/api/combos/combo-1",
        Some(&update.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let combo = state.repo.get_combo_by_id("combo-1").unwrap().unwrap();
    assert_eq!(combo.name, "fast-route-v2");
    let (status, body) = call(&state, "DELETE", "/api/combos/combo-1", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        call(&state, "GET", "/api/combos", None)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

// go: internal/handlers/dashboard/dashboard_test.go::TestApiKeysEndpoints
#[tokio::test]
async fn api2_dashboard_api_keys_endpoints() {
    let (_file, state) = open_state().await;
    let (status, initial) = call(&state, "GET", "/api/keys", None).await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial.as_array().unwrap().len(), 0);
    let (status, created) = call(
        &state,
        "POST",
        "/api/keys",
        Some(r#"{"name":"Generated Key"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert!(!created["id"].as_str().unwrap_or_default().is_empty());
    assert!(
        created["key"]
            .as_str()
            .unwrap_or_default()
            .starts_with("sk-")
    );
    let id = created["id"].as_str().unwrap();
    let (status, toggled) = call(&state, "PUT", &format!("/api/keys/{id}/toggle"), None).await;
    assert_eq!(status, StatusCode::OK, "{toggled}");
    assert_eq!(toggled["isActive"], false);
    let (status, body) = call(&state, "DELETE", &format!("/api/keys/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(state.repo.get_api_keys().unwrap().is_empty());
}

// go: internal/handlers/dashboard/dashboard_test.go::TestCustomModelsEndpoints
#[tokio::test]
async fn api2_dashboard_custom_models_endpoints() {
    let (_file, state) = open_state().await;
    let (status, initial) = call(&state, "GET", "/api/models/custom", None).await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    let model = json!({"providerAlias":"cc","id":"my-custom-model","type":"llm","name":"My Custom Model","caps":{"vision":true,"reasoning":true}});
    let (status, body) = call(
        &state,
        "POST",
        "/api/models/custom",
        Some(&model.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, models) = call(&state, "GET", "/api/models/custom", None).await;
    assert_eq!(status, StatusCode::OK, "{models}");
    assert_eq!(models["models"].as_array().unwrap().len(), 1);
    let (status, body) = call(
        &state,
        "DELETE",
        "/api/models/custom/cc%7Cmy-custom-model%7Cllm",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(state.repo.get_kv_scope("customModels").unwrap().is_empty());
    let model = json!({"providerAlias":"openrouter","id":"deepseek/deepseek-v4-1-flash","type":"llm","name":"DeepSeek V4.1 Flash"});
    let (status, body) = call(
        &state,
        "POST",
        "/api/models/custom",
        Some(&model.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        &state,
        "DELETE",
        "/api/models/custom/openrouter%7Cdeepseek/deepseek-v4-1-flash%7Cllm",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(state.repo.get_kv_scope("customModels").unwrap().is_empty());
}

// go: internal/handlers/dashboard/dashboard_test.go::TestDisabledModelsEndpoints
#[tokio::test]
async fn api2_dashboard_disabled_models_endpoints() {
    let (_file, state) = open_state().await;
    let (status, initial) = call(&state, "GET", "/api/models/disabled", None).await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/disabled/openai",
        Some(r#"["gpt-3.5-turbo","text-embedding-ada-002"]"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, disabled) = call(&state, "GET", "/api/models/disabled", None).await;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    assert_eq!(
        disabled["openai"],
        json!(["gpt-3.5-turbo", "text-embedding-ada-002"])
    );
}

// go: internal/handlers/dashboard/dashboard_test.go::TestSettingsEndpoints
#[tokio::test]
async fn api2_dashboard_settings_endpoints() {
    let (_file, state) = open_state().await;
    let (status, _) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &state,
        "PUT",
        "/api/settings",
        Some(r#"{"requireApiKey":true,"rtkEnabled":true,"theme":"dark"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, settings) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["requireApiKey"], true);
    assert_eq!(settings["theme"], "dark");
}

// go: internal/handlers/dashboard/dashboard_test.go::TestEdgeAndErrorCases
#[tokio::test]
async fn api2_dashboard_edge_and_error_cases() {
    let (_file, state) = open_state().await;
    for (method, uri, body, expected) in [
        (
            "POST",
            "/api/connections",
            r#"{"name":"test"}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            "DELETE",
            "/api/connections/unknown-connection",
            "",
            StatusCode::OK,
        ),
        (
            "DELETE",
            "/api/providers/unknown-provider",
            "",
            StatusCode::OK,
        ),
        (
            "PUT",
            "/api/connections/non-existent",
            r#"{"name":"foo"}"#,
            StatusCode::NOT_FOUND,
        ),
        (
            "POST",
            "/api/combos",
            r#"{"strategy":"fallback"}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            "PUT",
            "/api/combos/non-existent",
            r#"{"name":"foo"}"#,
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (status, body) = call(&state, method, uri, Some(body)).await;
        assert_eq!(status, expected, "{method} {uri}: {body}");
    }
    let (status, _) = call(&state, "PUT", "/api/keys/non-existent/toggle", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = call(
        &state,
        "POST",
        "/api/keys",
        Some(r#"{"id":"key-toggle-test","key":"sk-toggle-test"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        &state,
        "PUT",
        "/api/keys/key-toggle-test/toggle",
        Some(r#"{"isActive":false}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = call(
        &state,
        "POST",
        "/api/models/custom",
        Some(r#"{"unrelated":"field"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = call(
        &state,
        "POST",
        "/api/models/custom",
        Some(r#"{"key":"my-custom-key","value":{"name":"Custom Model 2"}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/disabled/anthropic",
        Some(r#"{"models":["claude-instant-1"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/disabled/cohere",
        Some(r#"{"disabledModels":["command-light"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
