use axum::http::StatusCode;
use serde_json::{Map, Value, json};

use super::super::settings_validate::{apply_codex_plan_order_update, validate_hook_settings};
use super::super::test_support::{call, test_state};

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

async fn put(state: &crate::ApiState, body: &str) -> (StatusCode, Value) {
    call(state, "PUT", "/api/settings", Some(body)).await
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleUpdateSettings_ProviderThinkingMode
#[tokio::test]
async fn update_settings_provider_thinking_mode() {
    let (_file, state) = test_state();
    for (body, want) in [
        (r#"{"providerThinking":{"cline":{"mode":"high"}}}"#, 200),
        (r#"{"providerThinking":{"openai":{"mode":"on"}}}"#, 200),
        (r#"{"providerThinking":{"gemini":{"mode":"banana"}}}"#, 400),
        (r#"{"providerThinking":{"gemini":{"mode":"none"}}}"#, 200),
        (r#"{"providerThinking":{"gemini":"high"}}"#, 400),
    ] {
        let (status, payload) = put(&state, body).await;
        assert_eq!(status.as_u16(), want, "{body}: {payload}");
    }
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleUpdateSettings_RejectsANonNumericQuota
#[tokio::test]
async fn update_settings_rejects_a_non_numeric_quota() {
    let (_file, state) = test_state();
    assert_eq!(put(&state, r#"{"defaultRpm":100}"#).await.0, 200);
    for key in ["defaultRpm", "defaultTpm", "defaultConcurrency"] {
        let (status, _) = put(&state, &format!(r#"{{"{key}":"100"}}"#)).await;
        assert_eq!(status, 400, "{key} as a string");
    }
    let raw = state.repo.get_settings_raw().unwrap();
    assert_eq!(raw["defaultRpm"], json!(100));
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleUpdateSettings_BlankOidcClientSecretPreservesStored
#[tokio::test]
async fn update_settings_blank_oidc_client_secret_preserves_stored() {
    let (_file, state) = test_state();
    state
        .repo
        .update_settings_raw(&map(json!({
            "oidcClientSecret": "super-secret-idp-client-value",
            "oidcIssuerUrl": "https://idp.example.com",
        })))
        .unwrap();
    for (body, want) in [
        (
            r#"{"oidcClientSecret":"","oidcClientId":"rotated-client-id"}"#,
            "super-secret-idp-client-value",
        ),
        (
            r#"{"oidcClientSecret":"   ","oidcClientId":"rotated-client-id"}"#,
            "super-secret-idp-client-value",
        ),
        (
            r#"{"oidcClientSecret":"rotated-secret","oidcClientId":"rotated-client-id"}"#,
            "rotated-secret",
        ),
    ] {
        let (status, payload) = put(&state, body).await;
        assert_eq!(status, 200, "{payload}");
        let raw = state.repo.get_settings_raw().unwrap();
        assert_eq!(raw["oidcClientSecret"], want, "{body}");
        assert_eq!(raw["oidcClientId"], "rotated-client-id");
    }
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleUpdateSettings_PasswordChange
#[tokio::test]
async fn update_settings_password_change() {
    let (_file, state) = test_state();
    assert_eq!(put(&state, r#"{"requireLogin":true}"#).await.0, 200);

    let (status, body) = put(
        &state,
        r#"{"newPassword":"s3cret-pass","currentPassword":""}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let raw = state.repo.get_settings_raw().unwrap();
    let hash = raw["password"].as_str().unwrap();
    assert!(
        !hash.is_empty() && hash != "s3cret-pass",
        "password must be stored hashed"
    );
    assert!(
        busbar_auth::verify_password(&state.auth, "s3cret-pass")
            .await
            .unwrap()
    );
    assert_eq!(body["hasPassword"], true);
    assert!(body.get("password").is_none(), "hash must not be returned");

    let (status, _) = put(
        &state,
        r#"{"newPassword":"other","currentPassword":"nope"}"#,
    )
    .await;
    assert_eq!(status, 401);

    let (status, body) = put(
        &state,
        r#"{"newPassword":"rotated-pass","currentPassword":"s3cret-pass"}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        busbar_auth::verify_password(&state.auth, "rotated-pass")
            .await
            .unwrap()
    );
    assert!(
        !busbar_auth::verify_password(&state.auth, "s3cret-pass")
            .await
            .unwrap()
    );
    assert!(!busbar_auth::verify_password(&state.auth, "").await.unwrap());
}

// go: internal/handlers/dashboard/settings_hooks_test.go::TestValidateHookSettingsAcceptsWellFormedLists
#[test]
fn validate_hook_settings_accepts_well_formed_lists() {
    let updates = map(json!({
        "preCallHooks": [{"url": "http://h1.local/check", "timeoutMs": 2500.0, "blocking": true}],
        "postCallHooks": [{"url": "http://h2.local/observe"}],
    }));
    validate_hook_settings(&updates).unwrap();
}

// go: internal/handlers/dashboard/settings_hooks_test.go::TestValidateHookSettingsIgnoresAbsentKeys
#[test]
fn validate_hook_settings_ignores_absent_keys() {
    validate_hook_settings(&map(json!({"rtkEnabled": true}))).unwrap();
}

// go: internal/handlers/dashboard/settings_hooks_test.go::TestValidateHookSettingsRefusesBadShapes
#[test]
fn validate_hook_settings_refuses_bad_shapes() {
    for (name, payload, want) in [
        (
            "non-array list",
            json!({"preCallHooks": "http://h.local"}),
            "preCallHooks must be an array",
        ),
        (
            "entry without url",
            json!({"preCallHooks": [{"timeoutMs": 500.0}]}),
            "url is required",
        ),
        (
            "entry is not an object",
            json!({"postCallHooks": ["http://h.local"]}),
            "must be an object",
        ),
        (
            "timeout is a string",
            json!({"preCallHooks": [{"url": "http://h.local", "timeoutMs": "500"}]}),
            "timeoutMs must be a number",
        ),
        (
            "blocking is a string",
            json!({"preCallHooks": [{"url": "http://h.local", "blocking": "yes"}]}),
            "blocking must be a boolean",
        ),
    ] {
        let err = validate_hook_settings(&map(payload)).expect_err(name);
        assert!(err.contains(want), "{name}: {err} should name {want}");
    }
}

// go: internal/handlers/dashboard/settings_hooks_test.go::TestSettingsEndpointPersistsHooks
#[tokio::test]
async fn settings_endpoint_persists_hooks() {
    let (_file, state) = test_state();
    let (status, _) = put(&state, r#"{"preCallHooks":[{"url":"http://h1.local/check","timeoutMs":2500,"blocking":true}],"postCallHooks":[{"url":"http://h2.local/observe"}]}"#).await;
    assert_eq!(status, 200);
    let (_, body) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(body["preCallHooks"][0]["url"], "http://h1.local/check");
    assert_eq!(body["preCallHooks"][0]["timeoutMs"], 2500);
    assert_eq!(body["preCallHooks"][0]["blocking"], true);
    assert_eq!(body["postCallHooks"][0]["url"], "http://h2.local/observe");
}

// go: internal/handlers/dashboard/settings_hooks_test.go::TestSettingsEndpointRefusesMalformedHook
#[tokio::test]
async fn settings_endpoint_refuses_malformed_hook() {
    let (_file, state) = test_state();
    let (status, _) = put(&state, r#"{"preCallHooks":[{"timeoutMs":500}]}"#).await;
    assert_eq!(status, 400);
}

// go: internal/handlers/dashboard/settings_codex_plan_order_test.go::TestApplyCodexPlanOrderUpdateNormalizes
#[test]
fn apply_codex_plan_order_update_normalizes() {
    let mut updates =
        map(json!({"codexPlanOrderTiers": ["Pro", " free ", "pro", "bogus", "", "go", 42]}));
    apply_codex_plan_order_update(&mut updates);
    assert_eq!(updates["codexPlanOrderTiers"], json!(["pro", "free", "go"]));
}

// go: internal/handlers/dashboard/settings_codex_plan_order_test.go::TestApplyCodexPlanOrderUpdateLeavesAbsentListAlone
#[test]
fn apply_codex_plan_order_update_leaves_absent_list_alone() {
    let mut updates = map(json!({"codexPlanOrderEnabled": true}));
    apply_codex_plan_order_update(&mut updates);
    assert!(!updates.contains_key("codexPlanOrderTiers"));
}

// go: internal/handlers/dashboard/settings_codex_plan_order_test.go::TestApplyCodexPlanOrderUpdateDropsNonArray
#[test]
fn apply_codex_plan_order_update_drops_non_array() {
    let mut updates = map(json!({"codexPlanOrderTiers": "pro,plus"}));
    apply_codex_plan_order_update(&mut updates);
    assert!(!updates.contains_key("codexPlanOrderTiers"));
}

// go: internal/handlers/dashboard/settings_codex_plan_order_test.go::TestSettingsEndpointPersistsCodexPlanOrder
#[tokio::test]
async fn settings_endpoint_persists_codex_plan_order() {
    let (_file, state) = test_state();
    let (status, _) = put(
        &state,
        r#"{"codexPlanOrderEnabled":true,"codexPlanOrderTiers":["pro","free"]}"#,
    )
    .await;
    assert_eq!(status, 200);
    let (_, body) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(body["codexPlanOrderEnabled"], true);
    let settings = busbar_db::settings::get_settings(&state.db).unwrap();
    assert!(settings.codex_plan_order_enabled);
    assert_eq!(settings.codex_plan_order_tiers.len(), 2);
}

// go: internal/handlers/dashboard/settings_webhook_test.go::TestWebhookEventsGETFlagsOnly
#[tokio::test]
async fn webhook_events_get_flags_only() {
    let (_file, state) = test_state();
    state
        .repo
        .update_settings_raw(&map(json!({
            "webhookEnabled": true,
            "webhookUrl": "http://127.0.0.1:9999/hook",
            "webhookSecret": "s3cret-hmac-key",
            "webhookEvents": {"usage": true},
        })))
        .unwrap();
    let (status, view) = call(&state, "GET", "/api/settings/webhook-events", None).await;
    assert_eq!(status, 200);
    assert_eq!(view["webhookEnabled"], true);
    assert_eq!(view["webhookConfigured"], true);
    assert_eq!(
        view["events"],
        json!({"usage": true, "quota": false, "error": false, "maskCredentials": true})
    );
    let text = view.to_string();
    assert!(
        !text.contains("s3cret-hmac-key") && !text.contains("127.0.0.1:9999"),
        "{text}"
    );
    assert!(view.get("webhookUrl").is_none() && view.get("webhookSecret").is_none());
}

// go: internal/handlers/dashboard/settings_webhook_test.go::TestSettingsGETHidesWebhookSecret
#[tokio::test]
async fn settings_get_hides_webhook_secret() {
    let (_file, state) = test_state();
    state
        .repo
        .update_settings_raw(&map(json!({"webhookSecret": "s3cret-hmac-key"})))
        .unwrap();
    let (status, body) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(status, 200);
    assert!(!body.to_string().contains("s3cret-hmac-key"));
}

// go: internal/handlers/dashboard/settings_webhook_test.go::TestWebhookEventsPOSTUnknownFlagRejected
#[tokio::test]
async fn webhook_events_post_unknown_flag_rejected() {
    let (_file, state) = test_state();
    let (status, _) = call(
        &state,
        "POST",
        "/api/settings/webhook-events",
        Some(r#"{"events":{"usage":true,"bogus":true}}"#),
    )
    .await;
    assert_eq!(status, 400);
}

// go: internal/handlers/dashboard/settings_webhook_flags_test.go::TestWebhookEventsPOSTChangesOnlyFlags
#[tokio::test]
async fn webhook_events_post_changes_only_flags() {
    let (_file, state) = test_state();
    state
        .repo
        .update_settings_raw(&map(json!({
            "webhookEnabled": true,
            "webhookUrl": "http://127.0.0.1:9999/hook",
            "webhookSecret": "s3cret-hmac-key",
            "webhookEvents": {"quota": true},
        })))
        .unwrap();
    let (status, view) = call(
        &state,
        "POST",
        "/api/settings/webhook-events",
        Some(r#"{"events":{"usage":true,"quota":false,"maskCredentials":false}}"#),
    )
    .await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["events"]["usage"], true);
    assert_eq!(view["events"]["quota"], false);
    assert_eq!(view["events"]["maskCredentials"], false);
    let stored = busbar_db::settings::get_settings(&state.db).unwrap();
    assert_eq!(stored.webhook_url, "http://127.0.0.1:9999/hook");
    assert_eq!(stored.webhook_secret, "s3cret-hmac-key");
    assert!(stored.webhook_enabled);
    assert!(stored.webhook_events.usage && !stored.webhook_events.quota);
    assert!(!stored.webhook_events.masking_enabled());
}
