use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::admin::test_support::{call, test_state};

fn connection(state: &crate::ApiState, id: &str, provider: &str, data: Value) {
    state
        .repo
        .create_provider_connection(
            id,
            provider,
            "apikey",
            "fixture",
            None,
            data.as_object().unwrap(),
        )
        .unwrap();
}

async fn create(state: &crate::ApiState, body: Value) -> (StatusCode, Value) {
    call(state, "POST", "/api/connections", Some(&body.to_string())).await
}

async fn update(state: &crate::ApiState, id: &str, body: Value) -> (StatusCode, Value) {
    call(
        state,
        "PUT",
        &format!("/api/connections/{id}"),
        Some(&body.to_string()),
    )
    .await
}

async fn listed(state: &crate::ApiState) -> (StatusCode, Value) {
    call(state, "GET", "/api/connections", None).await
}

// go: internal/handlers/dashboard/connections_grouping_test.go::TestSortProviderConnections_GroupsByProviderAndKeepsNullPriority
#[tokio::test]
async fn provider_connection_listing_groups_same_provider_accounts() {
    let (_file, state) = test_state();
    for (id, provider, name, priority) in [
        ("group-c1", "antigravity", "Account A", Some(1)),
        ("group-c2", "codex", "Account B", Some(2)),
        ("group-c3", "antigravity", "Account New", None),
    ] {
        state.repo.create_provider_connection(id, provider, "oauth", name, priority, &busbar_db::repo::Obj::new()).unwrap();
    }
    let (status, body) = call(&state, "GET", "/api/providers?provider=all&pageSize=100", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["connections"].as_array().unwrap();
    let providers = rows.iter().filter(|row| row["id"].as_str().is_some_and(|id| id.starts_with("group-"))).map(|row| row["provider"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(providers.len(), 3);
    assert!(providers[..2].iter().all(|provider| *provider == "antigravity"), "{providers:?}");
    assert_eq!(providers[2], "codex");
}

// go: internal/handlers/dashboard/connections_create_test.go::TestHandleCreateConnection_StoresModalFields
#[tokio::test]
async fn create_connection_stores_modal_fields() {
    let (_file, state) = test_state();
    let (status, created) = create(
        &state,
        json!({
            "provider":"clinepass", "authType":"apikey", "name":"ClinePass Production",
            "apiKey":"sk-cline-secret", "priority":7, "testStatus":"active",
            "proxyPoolId":"pool-42", "providerSpecificData":{"accountId":"acc-1"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let row = state
        .repo
        .get_provider_connection_by_id(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(row.name.as_deref(), Some("ClinePass Production"));
    assert_eq!(row.priority, Some(7));
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["apiKey"], "sk-cline-secret");
    assert_eq!(data["testStatus"], "active");
    assert_eq!(data["proxyPoolId"], "pool-42");
    assert_eq!(data["providerSpecificData"]["accountId"], "acc-1");
}

// go: internal/handlers/dashboard/connections_create_test.go::TestHandleCreateConnection_DefaultsPriorityToNextFreeSlot
#[tokio::test]
async fn create_connection_defaults_priority_to_next_free_slot() {
    let (_file, state) = test_state();
    let (_, first) = create(
        &state,
        json!({"provider":"deepseek","name":"First","apiKey":"k1"}),
    )
    .await;
    let (_, second) = create(
        &state,
        json!({"provider":"deepseek","name":"Second","apiKey":"k2"}),
    )
    .await;
    assert_eq!(
        state
            .repo
            .get_provider_connection_by_id(first["id"].as_str().unwrap())
            .unwrap()
            .unwrap()
            .priority,
        Some(1)
    );
    assert_eq!(
        state
            .repo
            .get_provider_connection_by_id(second["id"].as_str().unwrap())
            .unwrap()
            .unwrap()
            .priority,
        Some(2)
    );
}

// go: internal/handlers/dashboard/connections_create_test.go::TestHandleCreateConnection_KeepsLegacyDataString
#[tokio::test]
async fn create_connection_keeps_legacy_data_string() {
    let (_file, state) = test_state();
    let (status, created) = create(&state, json!({"provider":"cline","authType":"oauth","name":"OAuth Conn","data":"{\"refreshToken\":\"rt-1\",\"accessToken\":\"at-1\"}"})).await;
    assert_eq!(status, StatusCode::OK);
    let row = state
        .repo
        .get_provider_connection_by_id(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["refreshToken"], "rt-1");
    assert_eq!(data["accessToken"], "at-1");
}

// go: internal/handlers/dashboard/connections_create_test.go::TestHandleCreateConnection_NormalizesCookieJSONExport
#[tokio::test]
async fn create_connection_normalizes_cookie_json_export() {
    let (_file, state) = test_state();
    let cookies =
        r#"[{"name":"__Secure-1PSID","value":"psid"},{"name":"__Secure-1PSIDTS","value":"sidts"}]"#;
    let (status, created) = create(
        &state,
        json!({"provider":"gemini-web","authType":"cookie","name":"GW Web","apiKey":cookies}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let row = state
        .repo
        .get_provider_connection_by_id(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(
        data["apiKey"],
        "__Secure-1PSID=psid; __Secure-1PSIDTS=sidts"
    );
}

// go: internal/handlers/dashboard/connections_create_test.go::TestHandleCreateConnection_LeavesTokenCredentialsAlone
#[tokio::test]
async fn create_connection_leaves_token_credentials_alone() {
    let (_file, state) = test_state();
    let (status, created) = create(&state, json!({"provider":"deepseek-web","authType":"cookie","name":"DS Web","apiKey":"{\"value\":\"user-token-2\"}"})).await;
    assert_eq!(status, StatusCode::OK);
    let row = state
        .repo
        .get_provider_connection_by_id(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["apiKey"], r#"{"value":"user-token-2"}"#);
}

// go: internal/handlers/dashboard/connections_create_test.go::TestHandleCreateConnection_RefusesMalformedCookieJSON
#[tokio::test]
async fn create_connection_refuses_malformed_cookie_json() {
    let (_file, state) = test_state();
    let (status, _) = create(&state, json!({"provider":"gemini-web","authType":"cookie","name":"GW Web","apiKey":"[{\"name\":\"cookie\",\"value\":"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        state
            .repo
            .get_provider_connections("gemini-web", false)
            .unwrap()
            .is_empty()
    );
}

// go: internal/handlers/dashboard/connections_create_test.go::TestHandleCreateConnection_RequiresProvider
#[tokio::test]
async fn create_connection_requires_provider() {
    let (_file, state) = test_state();
    let (status, _) = create(&state, json!({"name":"No provider","apiKey":"k"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        state
            .repo
            .get_provider_connections("", false)
            .unwrap()
            .is_empty()
    );
}

// go: internal/handlers/dashboard/connections_create_test.go::TestHandleCreateConnection_HydratesCompatibleNodeData
#[tokio::test]
async fn create_connection_hydrates_compatible_node_data() {
    let (_file, state) = test_state();
    state
        .repo
        .create_provider_node(
            "openai-compatible-chat-wus",
            Some("openai-compatible"),
            Some("Node Name"),
            &json!({"prefix":"wus","apiType":"responses","baseUrl":"https://wus.example.com/v1"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap();
    let (status, created) = create(&state, json!({"provider":"openai-compatible-chat-wus","authType":"apikey","name":"Node key","apiKey":"sk-node-secret","providerSpecificData":{"prefix":"stale","baseUrl":"https://stale.example.com/v1","nodeName":"Stale","assignedModel":"pinned-model"}})).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let row = state
        .repo
        .get_provider_connection_by_id(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    let psd = &data["providerSpecificData"];
    assert_eq!(psd["prefix"], "wus");
    assert_eq!(psd["baseUrl"], "https://wus.example.com/v1");
    assert_eq!(psd["apiType"], "responses");
    assert_eq!(psd["nodeName"], "Node Name");
    assert_eq!(psd["assignedModel"], "pinned-model");
    assert_eq!(data["apiKey"], "sk-node-secret");
}

// go: internal/handlers/dashboard/connections_create_test.go::TestHandleCreateConnection_CompatibleNodeMissing
#[tokio::test]
async fn create_connection_refuses_missing_compatible_node() {
    let (_file, state) = test_state();
    let (status, _) = create(&state, json!({"provider":"openai-compatible-chat-missing","authType":"apikey","name":"Missing node","apiKey":"sk-missing"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        state
            .repo
            .get_provider_connections("", false)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn create_compatible_connection_without_assigned_model() {
    let (_file, state) = test_state();
    state
        .repo
        .create_provider_node(
            "openai-compatible-chat-unassigned",
            Some("openai-compatible"),
            Some("Unassigned Node"),
            &json!({"prefix":"unassigned","baseUrl":"https://unassigned.example.com/v1"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap();
    let (status, created) = create(&state, json!({
        "provider":"openai-compatible-chat-unassigned",
        "authType":"compatible",
        "name":"Unassigned key",
        "apiKey":"sk-unassigned"
    }))
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let row = state
        .repo
        .get_provider_connection_by_id(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert!(data["providerSpecificData"].get("assignedModel").is_none());
    assert!(data.get("defaultModel").is_none());
}

#[tokio::test]
async fn create_compatible_connection_accepts_unknown_test_status() {
    let (_file, state) = test_state();
    state
        .repo
        .create_provider_node(
            "openai-compatible-chat-unknown-status",
            Some("openai-compatible"),
            Some("Unknown Status Node"),
            &json!({"prefix":"unknown-status","baseUrl":"https://unknown.example.com/v1"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap();
    let (status, created) = create(&state, json!({
        "provider":"openai-compatible-chat-unknown-status",
        "authType":"compatible",
        "name":"Unchecked key",
        "apiKey":"sk-unchecked",
        "testStatus":"unknown"
    }))
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let row = state
        .repo
        .get_provider_connection_by_id(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["testStatus"], "unknown");
}

// go: internal/handlers/dashboard/connections_apikey_update_test.go::TestHandleUpdateConnection_APIKeyReplacement
#[tokio::test]
async fn update_connection_api_key_replacement_preserves_other_credentials() {
    let (_file, state) = test_state();
    connection(
        &state,
        "conn-key-rotate",
        "openai",
        json!({"apiKey":"sk-live-original","authToken":"bearer-token","testStatus":"error","lastError":{"message":"401 invalid key"},"providerSpecificData":{"baseUrl":"https://api.example.com/v1"}}),
    );
    for (body, key) in [
        (json!({"name":"Renamed"}), "sk-live-original"),
        (json!({"apiKey":"   "}), "sk-live-original"),
        (
            json!({"apiKey":"sk-live-replacement"}),
            "sk-live-replacement",
        ),
    ] {
        let (status, _) = update(&state, "conn-key-rotate", body).await;
        assert_eq!(status, StatusCode::OK);
        let row = state
            .repo
            .get_provider_connection_by_id("conn-key-rotate")
            .unwrap()
            .unwrap();
        let data: Value = serde_json::from_str(&row.data).unwrap();
        assert_eq!(data["apiKey"], key);
        assert_eq!(data["authToken"], "bearer-token");
        assert_eq!(
            data["providerSpecificData"]["baseUrl"],
            "https://api.example.com/v1"
        );
        assert_eq!(data["testStatus"], "error");
        assert_eq!(data["lastError"]["message"], "401 invalid key");
    }
}

// go: internal/handlers/dashboard/connections_apikey_update_test.go::TestMaskConnectionSecret
#[tokio::test]
async fn connection_mask_threshold_and_unicode_are_stable() {
    let (_file, state) = test_state();
    for (id, secret) in [
        ("mask-empty", ""),
        ("mask-short", "short-key"),
        ("mask-threshold", "123456789012"),
        ("mask-long", "sk-proj-1234567890abcdef"),
    ] {
        connection(&state, id, "deepseek", json!({"apiKey":secret}));
    }
    let (status, rows) = listed(&state).await;
    assert_eq!(status, StatusCode::OK);
    let rows = rows.as_array().unwrap();
    let empty = rows.iter().find(|row| row["id"] == "mask-empty").unwrap();
    assert!(empty.get("apiKeyMasked").is_none());
    for (id, expected) in [
        ("mask-short", "***"),
        ("mask-threshold", "***"),
        ("mask-long", "sk-pro••••••••••••••cdef"),
    ] {
        let row = rows.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(row["apiKeyMasked"], expected);
        assert!(serde_json::to_string(row).is_ok());
    }
}

// go: internal/handlers/dashboard/connections_apikey_update_test.go::TestSanitizeProviderConnection_ExposesOnlyMaskedCredentials
#[tokio::test]
async fn list_connections_exposes_only_masked_credentials() {
    let (_file, state) = test_state();
    connection(
        &state,
        "conn-mask-apikey",
        "openai",
        json!({"apiKey":"sk-abcdefghijklmnop"}),
    );
    connection(
        &state,
        "conn-mask-oauth",
        "gemini-cli",
        json!({"apiKey":"oauth-token-value-1234","accessToken":"oauth-access-token-9999"}),
    );
    connection(
        &state,
        "conn-mask-keyless",
        "ollama",
        json!({"providerSpecificData":{"baseUrl":"http://127.0.0.1:11434"}}),
    );
    let (status, rows) = listed(&state).await;
    assert_eq!(status, StatusCode::OK);
    let rows = rows.as_array().unwrap();
    let api = rows
        .iter()
        .find(|row| row["id"] == "conn-mask-apikey")
        .unwrap();
    assert_eq!(api["apiKeyMasked"], "sk-abc•••••••••mnop");
    let oauth = rows
        .iter()
        .find(|row| row["id"] == "conn-mask-oauth")
        .unwrap();
    assert_eq!(oauth["apiKeyMasked"], "oauth-•••••••••••••9999");
    let keyless = rows
        .iter()
        .find(|row| row["id"] == "conn-mask-keyless")
        .unwrap();
    assert!(keyless.get("apiKeyMasked").is_none());
    let response_json = serde_json::to_string(rows).unwrap();
    for secret in [
        "sk-abcdefghijklmnop",
        "oauth-access-token-9999",
        "oauth-token-value-1234",
    ] {
        assert!(!response_json.contains(secret), "secret leaked: {secret}");
    }
}

// go: internal/handlers/dashboard/connections_sanitize_test.go::TestSanitizeProviderConnection_DropsControlKey
#[tokio::test]
async fn list_connections_drops_provider_control_secrets() {
    let (_file, state) = test_state();
    connection(
        &state,
        "conn-control",
        "opendesign",
        json!({"apiKey":"sk-amr-runtime-key","providerSpecificData":{"controlKey":"vela_ctrl_secret_control_key","opendesignControlKey":"other-secret","baseUrl":"https://amr-link.open-design.ai/v1"}}),
    );
    let (_, rows) = listed(&state).await;
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "conn-control")
        .unwrap();
    assert!(!rows.to_string().contains("vela_ctrl_secret_control_key"));
    assert!(row.get("apiKey").is_none());
    assert_eq!(
        row["providerSpecificData"]["baseUrl"],
        "https://amr-link.open-design.ai/v1"
    );
}

// go: internal/handlers/dashboard/connections_sanitize_test.go::TestSanitizeProviderConnection_LastErrorAttribution
#[tokio::test]
async fn list_connections_keeps_last_error_attribution() {
    let (_file, state) = test_state();
    connection(
        &state,
        "conn-error-map",
        "openrouter",
        json!({"lastError":{"message":"Model is not supported","status":401,"model":"mimo-v2.5-free","source":"chat"}}),
    );
    connection(
        &state,
        "conn-error-string",
        "openrouter",
        json!({"lastError":"Connection timed out"}),
    );
    let (_, rows) = listed(&state).await;
    let map = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "conn-error-map")
        .unwrap();
    assert_eq!(map["lastError"], "Model is not supported");
    assert_eq!(map["lastErrorModel"], "mimo-v2.5-free");
    assert_eq!(map["lastErrorSource"], "chat");
    let string = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "conn-error-string")
        .unwrap();
    assert_eq!(string["lastError"], "Connection timed out");
    assert!(string.get("lastErrorModel").is_none());
}

// go: internal/handlers/dashboard/connections_sanitize_test.go::TestSanitizeProviderConnection_KeepsEnabledModels
#[tokio::test]
async fn list_connections_keeps_enabled_models() {
    let (_file, state) = test_state();
    connection(
        &state,
        "codex-1",
        "codex",
        json!({"providerSpecificData":{"enabledModels":["gpt-6-luna[1m]"],"authMethod":"oauth"}}),
    );
    let (_, rows) = listed(&state).await;
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "codex-1")
        .unwrap();
    assert_eq!(
        row["providerSpecificData"]["enabledModels"],
        json!(["gpt-6-luna[1m]"])
    );
}

// go: internal/handlers/dashboard/connections_allowprivate_test.go::TestHandleCreateConnection_PersistsAllowPrivateNetworking
#[tokio::test]
async fn create_connection_persists_allow_private_networking() {
    let (_file, state) = test_state();
    let (status, created) = create(&state, json!({"provider":"deepseek","name":"Local Gateway","apiKey":"sk-local","allowPrivateNetworking":true})).await;
    assert_eq!(status, StatusCode::OK);
    let row = state
        .repo
        .get_provider_connection_by_id(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["allowPrivateNetworking"], true);
}

// go: internal/handlers/dashboard/connections_allowprivate_test.go::TestHandleUpdateConnection_AllowPrivateNetworkingPersistence
#[tokio::test]
async fn update_connection_persists_allow_private_networking_toggle() {
    let (_file, state) = test_state();
    connection(
        &state,
        "conn-private",
        "deepseek",
        json!({"apiKey":"sk-local"}),
    );
    for enabled in [true, false] {
        let (status, _) = update(
            &state,
            "conn-private",
            json!({"allowPrivateNetworking":enabled}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let row = state
            .repo
            .get_provider_connection_by_id("conn-private")
            .unwrap()
            .unwrap();
        let data: Value = serde_json::from_str(&row.data).unwrap();
        assert_eq!(
            data["allowPrivateNetworking"].as_bool().unwrap_or(false),
            enabled
        );
    }
}

// go: internal/handlers/dashboard/connections_update_test.go::TestHandleUpdateConnection_AssignedModel
#[tokio::test]
async fn update_connection_assigned_model_preserves_credentials_and_psd() {
    let (_file, state) = test_state();
    connection(
        &state,
        "conn-model",
        "anthropic",
        json!({"apiKey":"sk-ant-secret","authToken":"bearer-token-123","providerSpecificData":{"existingConfig":"preserved-value"}}),
    );
    let (status, _) = update(
        &state,
        "conn-model",
        json!({"assignedModel":"claude-3-7-sonnet"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let row = state
        .repo
        .get_provider_connection_by_id("conn-model")
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["apiKey"], "sk-ant-secret");
    assert_eq!(data["authToken"], "bearer-token-123");
    assert_eq!(data["assignedModel"], "claude-3-7-sonnet");
    assert_eq!(
        data["providerSpecificData"]["existingConfig"],
        "preserved-value"
    );
}

// go: internal/handlers/dashboard/connections_media_test.go::TestHandleUpdateConnection_MediaPoolSeparation
#[tokio::test]
async fn update_connection_media_toggle_preserves_chat_activation() {
    let (_file, state) = test_state();
    connection(
        &state,
        "conn-media",
        "codex",
        json!({"accessToken":"token-pro","providerSpecificData":{"chatgptPlanType":"pro"}}),
    );
    let (status, _) = update(&state, "conn-media", json!({"mediaEnabled":false})).await;
    assert_eq!(status, StatusCode::OK);
    let row = state
        .repo
        .get_provider_connection_by_id("conn-media")
        .unwrap()
        .unwrap();
    assert_eq!(row.is_active, 1);
    let (_, rows) = listed(&state).await;
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "conn-media")
        .unwrap();
    assert_eq!(row["isActive"], 1);
    assert_eq!(row["mediaEnabled"], false);
}

// go: internal/handlers/dashboard/connections_name_conflict_test.go::TestHandleCreateConnection_NameConflict
#[tokio::test]
async fn create_connection_name_collision_requires_explicit_overwrite() {
    let (_file, state) = test_state();
    let (status, first) = create(
        &state,
        json!({"provider":"deepseek","name":"Key 1","apiKey":"k1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, conflict) = create(
        &state,
        json!({"provider":"deepseek","name":"Key 1","apiKey":"k2"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["code"], "PROVIDER_NAME_CONFLICT");
    assert_eq!(conflict["existingId"], first["id"]);
    assert_eq!(
        state
            .repo
            .get_provider_connections("deepseek", false)
            .unwrap()
            .len(),
        1
    );
}

// go: internal/handlers/dashboard/connections_name_conflict_test.go::TestGetProviderConnectionByName
#[tokio::test]
async fn provider_connection_name_lookup_distinguishes_provider_and_auth_type() {
    let (_file, state) = test_state();
    create(
        &state,
        json!({"provider":"deepseek","name":"Key 1","apiKey":"k1"}),
    )
    .await;
    assert!(
        state
            .repo
            .get_provider_connection_by_name("deepseek", "apikey", "Key 1")
            .unwrap()
            .is_some()
    );
    assert!(
        state
            .repo
            .get_provider_connection_by_name("deepseek", "oauth", "Key 1")
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .repo
            .get_provider_connection_by_name("openai", "apikey", "Key 1")
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .repo
            .get_provider_connection_by_name("deepseek", "apikey", "")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn update_connection_accepts_proxy_rotation() {
    let (_file, state) = test_state();
    connection(&state, "conn-rotate", "openai", json!({"apiKey":"sk-existing"}));
    for marker in ["__rotate_random__", "__rotate_rr__"] {
        let (status, _) = update(&state, "conn-rotate", json!({"proxyPoolId": marker})).await;
        assert_eq!(status, StatusCode::OK, "{marker}");
        let row = state.repo.get_provider_connection_by_id("conn-rotate").unwrap().unwrap();
        let data: Value = serde_json::from_str(&row.data).unwrap();
        assert_eq!(data["proxyPoolId"], marker);
    }
}

// go: internal/handlers/dashboard/connections_proxypool_test.go::TestHandleUpdateConnection_ProxyPoolBinding
#[tokio::test]
async fn update_connection_rejects_unknown_proxy_pool_without_mutation() {
    let (_file, state) = test_state();
    connection(
        &state,
        "conn-pool",
        "openai",
        json!({"apiKey":"sk-existing"}),
    );
    let (status, _) = update(&state, "conn-pool", json!({"proxyPoolId":"missing-pool"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let row = state
        .repo
        .get_provider_connection_by_id("conn-pool")
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["apiKey"], "sk-existing");
    assert!(data.get("proxyPoolId").is_none());
}

/// The edit form reads the fields it changes from the list, so each one has to come back.
#[tokio::test]
async fn the_account_limit_can_be_set_read_and_cleared() {
    let (_file, state) = test_state();
    connection(&state, "conn-limit", "openai", json!({"apiKey":"sk-x","providerSpecificData":{"region":"eu"}}));
    let (status, _) = update(&state, "conn-limit", json!({"providerSpecificData":{"maxConcurrent":3}})).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = listed(&state).await;
    assert_eq!(list[0]["providerSpecificData"]["maxConcurrent"], 3, "{list}");
    let (status, _) = update(&state, "conn-limit", json!({"providerSpecificData":{"maxConcurrent":null}})).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = listed(&state).await;
    assert!(list[0]["providerSpecificData"].get("maxConcurrent").is_none(), "{list}");
    let row = state.repo.get_provider_connection_by_id("conn-limit").unwrap().unwrap();
    assert!(row.data.contains(r#""region":"eu""#), "{}", row.data);
}
