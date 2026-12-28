use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::super::test_support::{call, test_state};

async fn backup_call(
    state: &crate::ApiState,
    method: &str,
    uri: &str,
    payload: Option<Value>,
    password: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, bytes::Bytes) {
    backup_call_with_cli(state, method, uri, payload, password, false).await
}

async fn backup_call_with_cli(
    state: &crate::ApiState,
    method: &str,
    uri: &str,
    payload: Option<Value>,
    password: Option<&str>,
    include_cli: bool,
) -> (StatusCode, axum::http::HeaderMap, bytes::Bytes) {
    let mut request = Request::builder().method(method).uri(uri);
    if include_cli {
        request = request.header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref());
    }
    if let Some(password) = password {
        request = request.header("x-9r-password", password);
    }
    let body = match payload {
        Some(payload) => {
            request = request.header("content-type", "application/json");
            Body::from(payload.to_string())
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
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, bytes)
}


// go: internal/handlers/dashboard/settings_test.go::TestHandleImportDatabase_PreservesLiveSecrets
#[tokio::test]
async fn database_import_preserves_live_secrets_when_backup_omits_them() {
    let (_file, state) = test_state();
    state.repo.update_settings_raw(json!({"requireLogin":false,"password":"live-hash","oidcClientSecret":"live-oidc-secret"}).as_object().unwrap()).unwrap();
    let (status, _, bytes) = backup_call_with_cli(&state, "POST", "/api/settings/database", Some(json!({"settings":{"appName":"Restored"},"providerConnections":[],"providerNodes":[],"proxyPools":[],"apiKeys":[],"combos":[],"modelAliases":{},"customModels":[],"mitmAlias":{},"pricing":{},"modelGroups":[]})), None, true).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let restored = state.repo.get_settings_raw().unwrap();
    assert_eq!(restored["password"], "live-hash");
    assert_eq!(restored["oidcClientSecret"], "live-oidc-secret");
    assert_eq!(restored["appName"], "Restored");

    // An empty secret in the payload means "not present here", not "clear it".
    let (status, _, bytes) = backup_call_with_cli(&state, "POST", "/api/settings/database", Some(json!({"settings":{"password":"","oidcClientSecret":""},"providerConnections":[],"combos":[],"apiKeys":[]})), None, true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    let emptied = state.repo.get_settings_raw().unwrap();
    assert_eq!(emptied["password"], "live-hash", "an empty payload password must not clear the stored hash");
    assert_eq!(emptied["oidcClientSecret"], "live-oidc-secret", "an empty payload secret must not clear the stored value");
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleImportDatabase_LegacyBackupPasswordWins
#[tokio::test]
async fn database_import_uses_password_from_legacy_backup() {
    let (_file, state) = test_state();
    state
        .repo
        .update_settings_raw(json!({"password":"live-hash"}).as_object().unwrap())
        .unwrap();
    let (status, _, bytes) = backup_call_with_cli(
        &state,
        "POST",
        "/api/settings/database",
        Some(json!({"settings":{"password":"legacy-hash","appName":"Legacy"}})),
        None,
        true,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let restored = state.repo.get_settings_raw().unwrap();
    assert_eq!(restored["password"], "legacy-hash");
    assert_eq!(restored["appName"], "Legacy");
}

// go: internal/handlers/dashboard/settings_export_auth_test.go::TestHandleExportDatabase_PasswordHeaderStillAuthorizes
#[tokio::test]
async fn database_export_accepts_password_header() {
    let (_file, state) = test_state();
    state
        .repo
        .update_settings_raw(
            json!({"password":"$2b$not-a-real-hash"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let (status, _, _) =
        backup_call(&state, "GET", "/api/settings/database", None, Some("wrong")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// go: internal/handlers/dashboard/settings_export_auth_test.go::TestHandleExportDatabase_AnonymousStillRefusedWhenPasswordRequired
#[tokio::test]
async fn database_export_refuses_anonymous_password_protected_request() {
    let (_file, state) = test_state();
    state
        .repo
        .update_settings_raw(
            json!({"password":"$2b$not-a-real-hash"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let app = crate::routes().dashboard.with_state(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/settings/database")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

// go: internal/handlers/dashboard/models_inventory_test.go::TestHandleGetModelInventory_ReportsDisabledState
#[tokio::test]
async fn model_inventory_reports_disabled_models_for_connected_provider() {
    let (_file, state) = test_state();
    state
        .repo
        .create_provider_connection(
            "conn-ds",
            "deepseek",
            "apikey",
            "DeepSeek",
            None,
            &json!({"apiKey":"sk-test"}).as_object().unwrap().clone(),
        )
        .unwrap();
    state
        .repo
        .set_kv("disabledModels", "ds", r#"["deepseek-chat"]"#)
        .unwrap();
    let (status, inventory) = call(&state, "GET", "/api/models/inventory", None).await;
    assert_eq!(status, StatusCode::OK);
    let provider = inventory["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["provider"] == "ds")
        .unwrap();
    assert_eq!(provider["connected"], true);
    assert_eq!(provider["active"], true);
    let models = provider["models"].as_array().unwrap();
    assert!(
        models
            .iter()
            .any(|model| model["id"] == "deepseek-chat" && model["disabled"] == true)
    );
    assert!(
        models
            .iter()
            .any(|model| model["id"] == "deepseek-reasoner" && model["disabled"] == false)
    );
}

// go: internal/handlers/dashboard/combos_sync_test.go::TestDisableModelPreservesPlainComboEntries
#[tokio::test]
async fn disabling_model_preserves_plain_combo_entries() {
    let (_file, state) = test_state();
    state
        .repo
        .create_combo(
            "plain-keep",
            "plain-keep",
            None,
            r#"["deepseek/deepseek-v4","ag/claude-sonnet-4-6"]"#,
            "",
            "fallback",
        )
        .unwrap();
    let (status, _) = call(
        &state,
        "PUT",
        "/api/models/disabled/kenari",
        Some(r#"{"disabledModels":["deepseek-v4"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        state
            .repo
            .get_combo_by_id("plain-keep")
            .unwrap()
            .unwrap()
            .models,
        r#"["deepseek/deepseek-v4","ag/claude-sonnet-4-6"]"#
    );
}

// go: internal/modelhealth/loop_test.go::TestOperatorEnableClearsSchedulerMark
#[tokio::test]
async fn operator_enable_clears_scheduler_mark() {
    let (_file, state) = test_state();
    state
        .repo
        .set_kv("disabledModels", "vsllm", r#"["m1"]"#)
        .unwrap();
    state
        .repo
        .set_kv(
            "modelHealth.failures",
            "vsllm/m1",
            r#"{"count":5,"disabledByScheduler":true}"#,
        )
        .unwrap();
    let (status, _) = call(&state, "PUT", "/api/models/disabled/vsllm", Some("[]")).await;
    assert_eq!(status, StatusCode::OK);
    let failures: Value =
        serde_json::from_str(&state.repo.get_kv("modelHealth.failures", "vsllm/m1").unwrap())
            .unwrap();
    assert_ne!(failures["disabledByScheduler"], json!(true));
    let audit: Value =
        serde_json::from_str(&state.repo.get_kv("modelHealth.audit", "log").unwrap()).unwrap();
    assert_eq!(audit.as_array().map(Vec::len), Some(1));
    assert_eq!(audit[0]["actor"], "operator");
}

// go: internal/handlers/dashboard/connections_ignoreratelimit_test.go::TestHandleUpdateConnection_IgnoreRateLimitToggle
#[tokio::test]
async fn connection_ignore_rate_limit_toggle_survives_unrelated_update() {
    let (_file, state) = test_state();
    state
        .repo
        .create_provider_connection(
            "conn-rate",
            "deepseek",
            "apikey",
            "DeepSeek",
            None,
            &json!({"apiKey":"sk-x"}).as_object().unwrap().clone(),
        )
        .unwrap();
    for (payload, expected) in [
        (json!({"ignoreRateLimit":true}), Some(true)),
        (json!({"name":"renamed"}), Some(true)),
        (json!({"ignoreRateLimit":false}), None),
    ] {
        let (status, _) = call(
            &state,
            "PUT",
            "/api/connections/conn-rate",
            Some(&payload.to_string()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let row = state
            .repo
            .get_provider_connection_by_id("conn-rate")
            .unwrap()
            .unwrap();
        let data: Value = serde_json::from_str(&row.data).unwrap();
        assert_eq!(
            data.get("ignoreRateLimit").and_then(Value::as_bool),
            expected
        );
    }
}

#[tokio::test]
async fn connection_edit_never_loses_or_corrupts_credentials() {
    let (_file, state) = test_state();
    let stored = json!({"accessToken":"at","refreshToken":"rt","expiresAt":"2027-01-01T00:00:00Z",
        "providerSpecificData":{"region":"west","mediaEnabled":true}});
    state
        .repo
        .create_provider_connection("conn-edit", "codex", "oauth", "Codex", None, stored.as_object().unwrap())
        .unwrap();
    let edit = async |payload: Value| {
        let (status, _) =
            call(&state, "PUT", "/api/connections/conn-edit", Some(&payload.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{payload}");
        let row = state.repo.get_provider_connection_by_id("conn-edit").unwrap().unwrap();
        serde_json::from_str::<Value>(&row.data).unwrap()
    };

    // An unreadable patch next to a valid field must not wipe the row.
    let data = edit(json!({"data":"not json","ignoreRateLimit":true})).await;
    assert_eq!((&data["accessToken"], &data["refreshToken"]), (&json!("at"), &json!("rt")));
    assert_eq!(data["ignoreRateLimit"], true);

    // The operator's expiry note lives in its own column, not in the token's expiry.
    let data = edit(json!({"expiresAt":"2030-05-05T00:00:00Z","expiryType":"subscription"})).await;
    assert_eq!(data["expiresAt"], "2027-01-01T00:00:00Z");

    let data = edit(json!({"apiKey":"  sk-new\n","data":"{\"providerSpecificData\":{\"tier\":\"pro\"}}"})).await;
    assert_eq!(data["apiKey"], "sk-new");
    assert_eq!(data["providerSpecificData"], json!({"region":"west","mediaEnabled":true,"tier":"pro"}));

    let data = edit(json!({"mediaEnabled":false,"allowPrivateNetworking":false,"assignedModel":null})).await;
    assert_eq!((&data["mediaEnabled"], &data["providerSpecificData"]["mediaEnabled"]), (&json!(false), &json!(false)));
    assert!(data.get("allowPrivateNetworking").is_none() && data.get("assignedModel").is_none());
}

// go: internal/handlers/dashboard/connections_ignoreratelimit_test.go::TestHandleCreateConnection_IgnoreRateLimitSeed
#[tokio::test]
async fn connection_create_stores_ignore_rate_limit_flag() {
    let (_file, state) = test_state();
    let (status, created) = call(
        &state,
        "POST",
        "/api/connections",
        Some(r#"{"provider":"deepseek","name":"DeepSeek","apiKey":"sk-x","ignoreRateLimit":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let row = state
        .repo
        .get_provider_connection_by_id(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&row.data).unwrap()["ignoreRateLimit"],
        true
    );
}

// go: internal/handlers/dashboard/connections_media_test.go::TestHandleUpdateConnection_MediaPoolSeparation
#[tokio::test]
async fn connection_media_kind_disable_keeps_chat_active() {
    let (_file, state) = test_state();
    state
        .repo
        .create_provider_connection(
            "conn-media-kinds",
            "codex",
            "oauth",
            "Codex",
            None,
            &json!({"accessToken":"token"}).as_object().unwrap().clone(),
        )
        .unwrap();
    let (status, _) = call(
        &state,
        "PUT",
        "/api/providers/conn-media-kinds",
        Some(r#"{"providerSpecificData":{"disabledKinds":["image","video"]}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let connection = state
        .repo
        .get_provider_connection_by_id("conn-media-kinds")
        .unwrap()
        .unwrap();
    assert_eq!(connection.is_active, 1);
    let disabled = state
        .repo
        .get_media_connections("codex", false, Some("image"), None)
        .unwrap();
    assert!(disabled.is_empty());
    let enabled = state
        .repo
        .get_media_connections("codex", false, Some("tts"), None)
        .unwrap();
    assert_eq!(enabled.len(), 1);
    assert_eq!(
        state.repo.get_media_connections("codex", true, Some("video"), None).unwrap().len(),
        0,
        "video is disabled too"
    );

    // mediaEnabled=false leaves the connection active for chat but out of the media pool.
    state
        .repo
        .create_provider_connection(
            "conn-media-toggle",
            "codex",
            "oauth",
            "Codex Pro",
            None,
            &json!({"accessToken":"token-pro","providerSpecificData":{"chatgptPlanType":"pro"}}).as_object().unwrap().clone(),
        )
        .unwrap();
    let (status, body) = call(&state, "PUT", "/api/connections/conn-media-toggle", Some(r#"{"mediaEnabled": false}"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let toggled = state.repo.get_provider_connection_by_id("conn-media-toggle").unwrap().unwrap();
    assert_eq!(toggled.is_active, 1, "the connection stays active for chat");
    assert!(
        !state
            .repo
            .get_media_connections("codex", true, Some("image"), None)
            .unwrap()
            .iter()
            .any(|connection| connection.id == "conn-media-toggle"),
        "the connection must be inactive for media requests"
    );
    let (status, list) = call(&state, "GET", "/api/connections", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let target = list
        .as_array()
        .or_else(|| list["connections"].as_array())
        .and_then(|rows| rows.iter().find(|row| row["id"] == "conn-media-toggle"))
        .unwrap_or_else(|| panic!("conn-media-toggle missing from GET /api/connections: {list}"));
    assert!(target["isActive"] == 1 || target["isActive"] == true, "{target}");
    assert_eq!(target["mediaEnabled"], false);

    // isActive=false takes the connection out of both chat and media.
    let (status, body) = call(&state, "PUT", "/api/connections/conn-media-toggle", Some(r#"{"isActive": false}"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let off = state.repo.get_provider_connection_by_id("conn-media-toggle").unwrap().unwrap();
    assert_eq!(off.is_active, 0);
    assert!(
        !state
            .repo
            .get_media_connections("codex", true, None, None)
            .unwrap()
            .iter()
            .any(|connection| connection.id == "conn-media-toggle"),
        "media must be inactive when isActive=0"
    );
}
