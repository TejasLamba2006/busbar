use axum::http::StatusCode;
use serde_json::{Value, json};

use super::super::keys_support::{validate_expiry, validate_metadata};
use super::super::test_support::{call, test_state};

async fn open_state() -> (tempfile::NamedTempFile, crate::ApiState) {
    let (file, state) = test_state();
    state
        .repo
        .update_settings_raw(json!({"requireLogin": false}).as_object().unwrap())
        .unwrap();
    (file, state)
}

async fn create_key(state: &crate::ApiState, name: &str) -> (String, String) {
    let (status, body) = call(
        state,
        "POST",
        "/api/keys",
        Some(&json!({"name": name}).to_string()),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    (
        body["id"].as_str().unwrap().to_owned(),
        body["key"].as_str().unwrap().to_owned(),
    )
}

async fn list_one(state: &crate::ApiState) -> Value {
    let (status, body) = call(state, "GET", "/api/keys", None).await;
    assert_eq!(status, 200, "{body}");
    let rows = body.as_array().unwrap();
    assert_eq!(rows.len(), 1, "expected exactly one key: {body}");
    rows[0].clone()
}

async fn put_key(state: &crate::ApiState, id: &str, body: Value) -> (StatusCode, Value) {
    call(
        state,
        "PUT",
        &format!("/api/keys/{id}"),
        Some(&body.to_string()),
    )
    .await
}

// go: internal/handlers/dashboard/apikeys_models_test.go::TestApiKeyModelsRouteRoundTrip
#[tokio::test]
async fn api_key_models_route_round_trip() {
    let (_file, state) = open_state().await;
    let (id, _) = create_key(&state, "Buyer A").await;
    let (_, initial) = call(&state, "GET", &format!("/api/keys/{id}/models"), None).await;
    assert_eq!(initial["models"], json!([]));
    let want = json!(["deepseek/deepseek-chat", "ds/deepseek-v4-pro"]);
    assert_eq!(
        call(
            &state,
            "PUT",
            &format!("/api/keys/{id}/models"),
            Some(&json!({"models":want}).to_string())
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(&state, "GET", &format!("/api/keys/{id}/models"), None)
            .await
            .1["models"],
        want
    );
    let narrower = json!(["deepseek/deepseek-chat"]);
    assert_eq!(
        call(
            &state,
            "PUT",
            &format!("/api/keys/{id}/models"),
            Some(&json!({"models":narrower}).to_string())
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(&state, "GET", &format!("/api/keys/{id}/models"), None)
            .await
            .1["models"],
        narrower
    );
    assert_eq!(
        call(
            &state,
            "PUT",
            &format!("/api/keys/{id}/models"),
            Some(r#"{"models":[]}"#)
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(&state, "GET", &format!("/api/keys/{id}/models"), None)
            .await
            .1["models"],
        json!([])
    );
}

// go: internal/handlers/dashboard/apikeys_models_test.go::TestApiKeyModelsRouteRejectsUnknownKey
#[tokio::test]
async fn api_key_models_route_rejects_unknown_key() {
    let (_file, state) = open_state().await;
    assert_eq!(
        call(
            &state,
            "PUT",
            "/api/keys/does-not-exist/models",
            Some(r#"{"models":["a/b"]}"#)
        )
        .await
        .0,
        404
    );
}

// go: internal/handlers/dashboard/apikeys_limits_test.go::TestCreateApiKeyAcceptsTheCeilings
#[tokio::test]
async fn create_api_key_accepts_the_ceilings() {
    let (_f, state) = open_state().await;
    let body = json!({"name": "Bounded Key", "tokenQuota": 10_000_000, "contextLimit": 200_000});
    let (status, resp) = call(&state, "POST", "/api/keys", Some(&body.to_string())).await;
    assert_eq!(status, 200, "{resp}");
    let row = list_one(&state).await;
    assert_eq!(row["tokenQuota"], 10_000_000);
    assert_eq!(row["contextLimit"], 200_000);
}

// go: internal/handlers/dashboard/apikeys_limits_test.go::TestCreateApiKeyWithoutCeilingsStaysUnbounded
#[tokio::test]
async fn create_api_key_without_ceilings_stays_unbounded() {
    let (_f, state) = open_state().await;
    create_key(&state, "Plain Key").await;
    let row = list_one(&state).await;
    assert_eq!(row["tokenQuota"], 0);
    assert_eq!(row["contextLimit"], 0);
}

// go: internal/handlers/dashboard/apikeys_limits_test.go::TestCreateApiKeyRejectsANegativeCeiling
#[tokio::test]
async fn create_api_key_rejects_a_negative_ceiling() {
    let (_f, state) = open_state().await;
    for payload in [
        json!({"name":"Bad Quota","tokenQuota":-1}),
        json!({"name":"Bad Context","contextLimit":-5}),
    ] {
        let (status, _) = call(&state, "POST", "/api/keys", Some(&payload.to_string())).await;
        assert_eq!(status, 400, "{payload}");
    }
    let (_, body) = call(&state, "GET", "/api/keys", None).await;
    assert_eq!(
        body.as_array().unwrap().len(),
        0,
        "a refused create left a key behind"
    );
}

// go: internal/handlers/dashboard/apikeys_limits_test.go::TestUpdateApiKeyPolicySetsTheContextLimit
#[tokio::test]
async fn update_api_key_policy_sets_the_context_limit() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "Context Key").await;
    assert_eq!(
        put_key(&state, &id, json!({"contextLimit": 128_000}))
            .await
            .0,
        200
    );
    assert_eq!(list_one(&state).await["contextLimit"], 128_000);
    assert_eq!(
        put_key(&state, &id, json!({"name": "Renamed"})).await.0,
        200
    );
    assert_eq!(
        list_one(&state).await["contextLimit"],
        128_000,
        "a rename must preserve the ceiling"
    );
}

// go: internal/handlers/dashboard/apikeys_limits_test.go::TestUpdateApiKeyPolicyRejectsANegativeContextLimit
#[tokio::test]
async fn update_api_key_policy_rejects_a_negative_context_limit() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "Negative Context Key").await;
    assert_eq!(
        put_key(&state, &id, json!({"contextLimit": -1})).await.0,
        400
    );
}

// go: internal/handlers/dashboard/apikeys_create_name_test.go::TestHandleCreateApiKeyNameIsTrimmedAndCapped
#[tokio::test]
async fn create_api_key_name_is_trimmed_and_capped() {
    let long = "a".repeat(100);
    let too_long = "a".repeat(101);
    let cases: Vec<(Value, Option<&str>)> = vec![
        (json!({"name": "Production Key"}), Some("Production Key")),
        (json!({"name": "  Staging Key  "}), Some("Staging Key")),
        (json!({"name": "   "}), Some("")),
        (json!({}), Some("")),
        (json!({"name": long}), Some(long.as_str())),
        (json!({"name": too_long}), None),
    ];
    for (body, want) in cases {
        let (_f, state) = test_state();
        let (status, resp) = call(&state, "POST", "/api/keys", Some(&body.to_string())).await;
        match want {
            Some(name) => {
                assert_eq!(status, 200, "{body}: {resp}");
                let row = list_one(&state).await;
                assert_eq!(row["name"].as_str().unwrap_or_default(), name);
            }
            None => {
                assert_eq!(status, 400);
                assert!(resp.to_string().contains("name is too long"), "{resp}");
                assert!(state.repo.get_api_keys().unwrap().is_empty());
            }
        }
    }
}

// go: internal/handlers/dashboard/apikeys_budget_test.go::TestUpdateApiKeyBudgetRoundTrip
#[tokio::test]
async fn update_api_key_budget_round_trip() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "Budget Key").await;
    let seed = json!({"rateLimitRpm":60,"rateLimitTpm":10000,"rateLimitConcurrency":4,"tokenQuota":500000,"queueTimeoutMs":15000});
    let (status, resp) = put_key(&state, &id, seed).await;
    assert_eq!(status, 200);
    assert_eq!(resp["limits"]["tokenQuota"], 500000);
    assert_eq!(resp["limits"]["queueTimeoutMs"], 15000);
    let row = list_one(&state).await;
    assert_eq!(row["tokenQuota"], 500000);
    assert_eq!(row["queueTimeoutMs"], 15000);
    assert_eq!(
        put_key(&state, &id, json!({"name": "Renamed Key"})).await.0,
        200
    );
    let row = list_one(&state).await;
    assert_eq!(row["tokenQuota"], 500000);
    assert_eq!(row["queueTimeoutMs"], 15000);
    assert_eq!(row["rateLimitRpm"], 60);
    assert_eq!(row["rateLimitConcurrency"], 4);
}

// go: internal/handlers/dashboard/apikeys_budget_test.go::TestUpdateApiKeyRejectsNegativeBudget
#[tokio::test]
async fn update_api_key_rejects_negative_budget() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "Negative Key").await;
    for body in [json!({"tokenQuota": -1}), json!({"queueTimeoutMs": -5})] {
        assert_eq!(put_key(&state, &id, body.clone()).await.0, 400, "{body}");
    }
}

// go: internal/handlers/dashboard/apikeys_session_caps_test.go::TestUpdateApiKeyAcceptsSessionCaps
#[tokio::test]
async fn update_api_key_accepts_session_caps() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "Capped").await;
    let (status, _) = put_key(
        &state,
        &id,
        json!({"maxBudgetPerSession":2_500_000,"maxIterations":200,"requireSessionID":true}),
    )
    .await;
    assert_eq!(status, 200);
    let row = list_one(&state).await;
    assert_eq!(row["maxBudgetPerSession"], 2_500_000);
    assert_eq!(row["maxIterations"], 200);
    assert_eq!(row["requireSessionID"], true);
    assert_eq!(
        put_key(&state, &id, json!({"name": "Renamed"})).await.0,
        200
    );
    assert_eq!(list_one(&state).await["maxIterations"], 200);
    assert_eq!(
        put_key(&state, &id, json!({"maxBudgetPerSession": 0}))
            .await
            .0,
        200
    );
    assert_eq!(list_one(&state).await["maxBudgetPerSession"], 0);
    assert_eq!(
        put_key(&state, &id, json!({"maxIterations": -1})).await.0,
        400,
        "negative maxIterations"
    );
}

// go: internal/handlers/dashboard/apikeys_bulk_test.go::TestHandleBulkDeleteApiKeysPartialSuccess
#[tokio::test]
async fn bulk_delete_api_keys_partial_success() {
    let (_f, state) = open_state().await;
    let (first, _) = create_key(&state, "First").await;
    let (second, _) = create_key(&state, "Second").await;
    let (third, _) = create_key(&state, "Survivor").await;
    let body = json!({"ids": [first, "no-such-key", second]});
    let (status, resp) = call(&state, "DELETE", "/api/keys/bulk", Some(&body.to_string())).await;
    assert_eq!(status, 200, "{resp}");
    assert_eq!(resp["deleted"], json!([first, second]));
    assert_eq!(
        resp["failed"],
        json!([{"id": "no-such-key", "error": "Key not found"}])
    );
    assert!(state.repo.get_api_key_by_id(&first).unwrap().is_none());
    assert!(state.repo.get_api_key_by_id(&second).unwrap().is_none());
    assert!(state.repo.get_api_key_by_id(&third).unwrap().is_some());
}

// go: internal/handlers/dashboard/apikeys_bulk_test.go::TestHandleBulkDeleteApiKeysRequiresIDs
#[tokio::test]
async fn bulk_delete_api_keys_requires_ids() {
    let (_f, state) = open_state().await;
    for body in ["{}", r#"{"ids":[]}"#, r#"{"ids":"#] {
        let (status, _) = call(&state, "DELETE", "/api/keys/bulk", Some(body)).await;
        assert_eq!(status, 400, "{body}");
    }
}

// go: internal/handlers/dashboard/apikeys_bulk_test.go::TestHandleBulkDeleteApiKeysCapsAt50
#[tokio::test]
async fn bulk_delete_api_keys_caps_at_50() {
    let (_f, state) = open_state().await;
    let ids: Vec<String> = (0..51).map(|i| format!("id-{i:02}")).collect();
    let (status, resp) = call(
        &state,
        "DELETE",
        "/api/keys/bulk",
        Some(&json!({"ids": ids}).to_string()),
    )
    .await;
    assert_eq!(status, 400);
    assert!(resp.to_string().contains("50"), "{resp}");
    let (status, resp) = call(
        &state,
        "DELETE",
        "/api/keys/bulk",
        Some(&json!({"ids": &ids[..50]}).to_string()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(resp["failed"].as_array().unwrap().len(), 50);
    assert_eq!(resp["deleted"].as_array().map_or(0, Vec::len), 0);
}

const IMPORT_KEY: &str = "sk-handlerimport-0123456789abcdef";

async fn import(state: &crate::ApiState, body: Value) -> (StatusCode, Value) {
    call(state, "POST", "/api/keys/import", Some(&body.to_string())).await
}

// go: internal/handlers/dashboard/apikeys_import_test.go::TestHandleImportApiKeyCreatesThenReplays
#[tokio::test]
async fn import_api_key_creates_then_replays() {
    let (_f, state) = test_state();
    let body = json!({"id": "550e8400-e29b-41d4-a716-446655440000", "key": IMPORT_KEY, "name": "Imported"});
    let (status, created) = import(&state, body.clone()).await;
    assert_eq!(status, 201, "{created}");
    assert!(created["key"].as_str().unwrap().contains('•'), "{created}");
    assert!(created.get("keyHash").is_none() && created.get("lookupHash").is_none());
    let (status, replayed) = import(&state, body).await;
    assert_eq!(status, 200);
    assert_eq!(replayed["created"], false);
    assert_eq!(replayed["id"], created["id"]);
    state
        .repo
        .update_settings_raw(json!({"requireLogin": false}).as_object().unwrap())
        .unwrap();
    assert_eq!(
        list_one(&state).await["key"],
        "",
        "stored secret must be withheld"
    );
}

// go: internal/handlers/dashboard/apikeys_import_test.go::TestHandleImportApiKeyRefusesBadRequests
#[tokio::test]
async fn import_api_key_refuses_bad_requests() {
    let cases = [
        (json!({"name": "No secret"}), Some("key is required")),
        (json!({"key": "sk-short"}), None),
        (json!({"key": format!("{IMPORT_KEY}\n")}), None),
        (json!({"id": "not-a-uuid", "key": IMPORT_KEY}), None),
        (
            json!({"key": IMPORT_KEY, "name": "a".repeat(101)}),
            Some("name is too long"),
        ),
    ];
    for (body, text) in cases {
        let (_f, state) = test_state();
        let (status, resp) = import(&state, body.clone()).await;
        assert_eq!(status, 400, "{body}: {resp}");
        if let Some(text) = text {
            assert!(resp.to_string().contains(text), "{resp}");
        }
        assert!(state.repo.get_api_keys().unwrap().is_empty());
    }
}

// go: internal/handlers/dashboard/apikeys_import_test.go::TestHandleImportApiKeyConflictKeepsStoredSecret
#[tokio::test]
async fn import_api_key_conflict_keeps_stored_secret() {
    let (_f, state) = test_state();
    let seed = "550e8400-e29b-41d4-a716-446655440001";
    assert_eq!(
        import(&state, json!({"id": seed, "key": IMPORT_KEY}))
            .await
            .0,
        201
    );
    let (status, _) = import(
        &state,
        json!({"id": seed, "key": "sk-handlerimport-0123456789zzzzzz"}),
    )
    .await;
    assert_eq!(status, 409);
    let keys = state.repo.get_api_keys().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].id, seed);
}

// go: internal/handlers/dashboard/apikeys_import_test.go::TestHandleImportApiKeyDuplicateSecretNoIDIsConflict
#[tokio::test]
async fn import_api_key_duplicate_secret_no_id_is_conflict() {
    let (_f, state) = test_state();
    assert_eq!(
        import(
            &state,
            json!({"id": "550e8400-e29b-41d4-a716-446655440002", "key": IMPORT_KEY})
        )
        .await
        .0,
        201
    );
    assert_eq!(import(&state, json!({"key": IMPORT_KEY})).await.0, 409);
    assert_eq!(state.repo.get_api_keys().unwrap().len(), 1);
}

// go: internal/handlers/dashboard/apikeys_metadata_validate_test.go::TestValidateAPIKeyExpiry
#[test]
fn validate_api_key_expiry() {
    for ok in [
        "",
        "2026-12-31T23:59:59Z",
        "2026-12-31T23:59:59.5Z",
        "2027-01-01T00:00:00+07:00",
    ] {
        validate_expiry(ok).unwrap_or_else(|e| panic!("{ok:?}: {e}"));
    }
    for bad in ["2026-12-31", "2026-12-31 23:59:59", "31-12-2026", "never"] {
        assert!(validate_expiry(bad).is_err(), "{bad:?}");
    }
}

// go: internal/handlers/dashboard/apikeys_metadata_validate_test.go::TestValidateAPIKeyMetadata
#[test]
fn validate_api_key_metadata() {
    let oversized = format!(r#"{{"notes":"{}"}}"#, "x".repeat(2048));
    let cases: Vec<(&str, &str)> = vec![
        ("", ""),
        ("{}", ""),
        (
            r#"{"customerId":"acme","priceCents":5000,"billingCycle":"monthly","contact":"ops@acme.test","notes":"renewed by invoice"}"#,
            "",
        ),
        (r#"{"customerId":"acme","priceCents":0}"#, ""),
        ("{", "metadata must be a JSON object"),
        ("null", "metadata must be a JSON object"),
        ("[]", "metadata must be a JSON object"),
        (
            r#"{"customerID":"acme"}"#,
            r#"metadata has unknown key "customerID""#,
        ),
        (
            r#"{"tier":"gold"}"#,
            "accepted: allowedConnections, billingCycle, contact, customerId, notes, priceCents, scopes",
        ),
        (
            r#"{"scopes":["lease:exclusive"],"allowedConnections":["conn-a","conn-b"]}"#,
            "",
        ),
        (
            r#"{"scopes":["lease:whatever"]}"#,
            "metadata.scopes scopes must be one of lease:exclusive",
        ),
        (
            r#"{"allowedConnections":[]}"#,
            "metadata.allowedConnections must be a non-empty array",
        ),
        (
            r#"{"priceCents":"5000"}"#,
            "metadata.priceCents must be a whole number of cents",
        ),
        (
            r#"{"priceCents":5000.5}"#,
            "metadata.priceCents must be a whole number of cents",
        ),
        (
            r#"{"priceCents":-1}"#,
            "metadata.priceCents must be between 0 and",
        ),
        (
            r#"{"customerId":"   "}"#,
            "metadata.customerId must not be empty",
        ),
        (
            r#"{"customerId":7}"#,
            "metadata.customerId must be a string",
        ),
        (
            r#"{"billingCycle":"weekly"}"#,
            "metadata.billingCycle must be one of one-off, monthly, quarterly, yearly",
        ),
        (oversized.as_str(), "metadata must be at most 2048 bytes"),
    ];
    for (meta, want) in cases {
        match (validate_metadata(meta), want) {
            (Ok(()), "") => {}
            (Err(e), want) if !want.is_empty() => assert!(e.contains(want), "{meta}: {e}"),
            (other, want) => panic!("{meta}: got {other:?}, want {want:?}"),
        }
    }
}

// go: internal/handlers/dashboard/apikeys_metadata_validate_test.go::TestHandleUpdateApiKey_RejectsUnusableContractFields
#[tokio::test]
async fn update_api_key_rejects_unusable_contract_fields() {
    let (_f, state) = test_state();
    state
        .repo
        .create_api_key(busbar_db::repo::CreateApiKeyParams {
            id: "key-contract".into(),
            key: "sk-contract".into(),
            name: Some("Contract".into()),
            machine_id: Some("machine-1".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .unwrap();
    for (body, want) in [
        (
            json!({"expiresAt":"31-12-2026","rateLimitRpm":42}),
            "expiresAt must be an RFC3339 timestamp",
        ),
        (
            json!({"metadata":"not json","rateLimitRpm":42}),
            "metadata must be a JSON object",
        ),
        (
            json!({"metadata":"{\"customerID\":\"acme\"}"}),
            "unknown key \"customerID\"",
        ),
    ] {
        let (status, resp) = put_key(&state, "key-contract", body.clone()).await;
        assert_eq!(status, 400, "{body}");
        let message = resp["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(want), "{message} should name {want}");
        let stored = state
            .repo
            .get_api_key_by_id("key-contract")
            .unwrap()
            .unwrap();
        assert!(
            stored
                .extra
                .get("expiresAt")
                .is_none_or(|v| v.as_str().unwrap_or("").is_empty())
        );
        assert!(
            stored
                .extra
                .get("metadata")
                .is_none_or(|v| v.as_str().unwrap_or("").is_empty())
        );
        assert!(
            stored
                .extra
                .get("rateLimitRPM")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                == 0,
            "a refused policy must not half-apply"
        );
    }
    let body = json!({"expiresAt":"2027-06-30T00:00:00Z","metadata":"{\"customerId\":\"acme\",\"priceCents\":5000,\"billingCycle\":\"monthly\"}","rateLimitRpm":42});
    assert_eq!(put_key(&state, "key-contract", body).await.0, 200);
    let stored = state
        .repo
        .get_api_key_by_id("key-contract")
        .unwrap()
        .unwrap();
    assert_eq!(stored.extra["expiresAt"], "2027-06-30T00:00:00Z");
    let meta: Value = serde_json::from_str(stored.extra["metadata"].as_str().unwrap()).unwrap();
    assert_eq!(meta["customerId"], "acme");
    assert_eq!(meta["priceCents"], 5000);
    assert_eq!(stored.extra["rateLimitRPM"], 42);
}

// go: internal/handlers/dashboard/apikeys_note_test.go::TestHandleUpdateApiKeyNoteRoundTrips
#[tokio::test]
async fn update_api_key_note_round_trips() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "CI Key").await;
    assert_eq!(
        put_key(&state, &id, json!({"note": "for the ci pipeline"}))
            .await
            .0,
        200
    );
    assert_eq!(list_one(&state).await["note"], "for the ci pipeline");
    assert_eq!(
        put_key(&state, &id, json!({"name": "Renamed"})).await.0,
        200
    );
    assert_eq!(list_one(&state).await["note"], "for the ci pipeline");
    assert_eq!(put_key(&state, &id, json!({"note": ""})).await.0, 200);
    assert_eq!(list_one(&state).await["note"], "");
}

// go: internal/handlers/dashboard/apikeys_note_test.go::TestHandleUpdateApiKeyNoteIsCapped
#[tokio::test]
async fn update_api_key_note_is_capped() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "CI Key").await;
    assert_eq!(
        put_key(&state, &id, json!({"note": "a".repeat(501)}))
            .await
            .0,
        400
    );
}

// go: internal/handlers/dashboard/apikeys_note_test.go::TestHandleUpdateApiKeyNoteUnknownID
#[tokio::test]
async fn update_api_key_note_unknown_id() {
    let (_f, state) = open_state().await;
    assert_eq!(
        put_key(&state, "no-such-key", json!({"note": "x"})).await.0,
        404
    );
}

async fn key_models(state: &crate::ApiState, id: &str) -> Value {
    let (status, body) = call(state, "GET", &format!("/api/keys/{id}/models"), None).await;
    assert_eq!(status, 200, "{body}");
    body
}

// go: internal/handlers/dashboard/apikeys_reveal_test.go::TestApiKeySecretIsReadableAgain
#[tokio::test]
async fn api_key_secret_is_readable_again() {
    let (_f, state) = open_state().await;
    let (_, full) = create_key(&state, "Readable Key").await;
    let row = list_one(&state).await;
    assert_eq!(row["key"], full.as_str());
    let masked = row["keyDisplay"].as_str().unwrap();
    assert!(!masked.is_empty() && masked != full && !masked.contains(&full));
}

// go: internal/handlers/dashboard/apikeys_reveal_test.go::TestApiKeySecretHiddenFromApiKeyCallers
#[tokio::test]
async fn api_key_secret_hidden_from_api_key_callers() {
    let (_f, state) = test_state();
    state
        .repo
        .update_settings_raw(json!({"requireLogin": true}).as_object().unwrap())
        .unwrap();
    let (id, secret) = create_key(&state, "Other Key").await;
    let request = axum::http::Request::builder()
        .uri("/api/keys")
        .header("authorization", format!("Bearer {secret}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, _, bytes) = super::super::test_support::send(&state, request).await;
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.to_string().contains(&secret),
        "leaked the secret: {body}"
    );
    let row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id.as_str())
        .unwrap();
    assert_eq!(row["key"], "");
    assert!(!row["keyDisplay"].as_str().unwrap().is_empty());
}

// go: internal/handlers/dashboard/apikeys_reveal_test.go::TestApiKeyFromBeforeHashingIsNotFabricated
#[tokio::test]
async fn api_key_from_before_hashing_is_not_fabricated() {
    let (_f, state) = open_state().await;
    create_key(&state, "Modern Key").await;
    state
        .repo
        .create_api_key(busbar_db::repo::CreateApiKeyParams {
            id: "legacy-row".into(),
            key: "sk-legacy-secret-value".into(),
            name: Some("Legacy".into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .unwrap();
    state
        .repo
        .hash_api_key_row("legacy-row", "verifier", "legacy-lookup", "sk-leg…alue")
        .unwrap();
    let (_, body) = call(&state, "GET", "/api/keys", None).await;
    let row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "legacy-row")
        .expect("legacy row");
    assert_eq!(row["key"], "");
    assert_eq!(row["keyDisplay"], "sk-leg…alue");
}

fn plan(id: &str, name: &str, extra: Value) -> busbar_db::repo::Plan {
    let mut value = json!({"id": id, "name": name});
    value
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(value).unwrap()
}

fn insert_spend(state: &crate::ApiState, raw_key: &str, cost: f64, prompt: i64, completion: i64) {
    state
        .repo
        .db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO usageHistory(timestamp,apiKey,promptTokens,completionTokens,cost,status) VALUES(?1,?2,?3,?4,?5,'success')",
                rusqlite::params![
                    chrono::Utc::now().to_rfc3339(),
                    busbar_chat::usage_log::mask_api_key(raw_key),
                    prompt,
                    completion,
                    cost
                ],
            )
            .map_err(|e| busbar_db::Error::Db(e.to_string()))
            .map(|_| ())
        })
        .unwrap();
}

async fn budget(state: &crate::ApiState, id: &str) -> (StatusCode, Value) {
    call(state, "GET", &format!("/api/keys/{id}/budget"), None).await
}

#[tokio::test]
async fn a_usd_budget_names_the_usage_that_has_no_price() {
    let (_f, state) = open_state().await;
    let (id, full) = create_key(&state, "Unpriced Key").await;
    assert_eq!(put_key(&state, &id, json!({"limitMicros": 2_000_000, "budgetPeriod": "daily"})).await.0, 200);
    let seed = |age_days: i64, provider: &str, model: &str, cost: f64| {
        let at = (chrono::Utc::now() - chrono::Duration::days(age_days)).to_rfc3339();
        let key = busbar_chat::usage_log::mask_api_key(&full);
        state
            .repo
            .db()
            .with(|conn| {
                conn.execute(
                    "INSERT INTO usageHistory(timestamp,apiKey,provider,model,promptTokens,completionTokens,cost,status) VALUES(?1,?2,?3,?4,30,10,?5,'success')",
                    rusqlite::params![at, key, provider, model, cost],
                )
                .map_err(|e| busbar_db::Error::Db(e.to_string()))
            })
            .unwrap();
    };
    seed(0, "openai", "gpt-4o", 0.25);
    // Really free, so nothing to warn about.
    seed(0, "openrouter", "some/model-xyz:free", 0.0);
    seed(0, "opencode", "big-pickle", 0.0);
    assert!(budget(&state, &id).await.1.get("unpriced").is_none());

    seed(0, "my-node", "house-model-xyz", 0.0);
    seed(0, "my-node", "house-model-xyz", 0.0);
    seed(3, "my-node", "last-week-model-xyz", 0.0);
    let (status, got) = budget(&state, &id).await;
    assert_eq!(status, 200);
    assert_eq!(
        got["unpriced"],
        json!([{"provider": "my-node", "model": "house-model-xyz", "requests": 2, "tokens": 80}])
    );
    assert_eq!((got["spentMicros"].as_i64(), &got["status"]), (Some(250_000), &json!("ok")));
    assert_eq!(put_key(&state, &id, json!({"limitMicros": 0, "limitTokens": 1000})).await.0, 200);
    assert!(budget(&state, &id).await.1.get("unpriced").is_none(), "no USD limit, no warning");
}

// go: internal/handlers/dashboard/apikeys_budget_read_test.go::TestGetApiKeyBudgetUnknownID
#[tokio::test]
async fn get_api_key_budget_unknown_id() {
    let (_f, state) = open_state().await;
    assert_eq!(budget(&state, "does-not-exist").await.0, 404);
}

// go: internal/handlers/dashboard/apikeys_budget_read_test.go::TestGetApiKeyBudgetUnarmed
#[tokio::test]
async fn get_api_key_budget_unarmed() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "Unarmed Budget Key").await;
    let (status, got) = budget(&state, &id).await;
    assert_eq!(status, 200);
    assert_eq!(got["armed"], false);
    assert_eq!(
        (got["limitMicros"].as_i64(), got["limitTokens"].as_i64()),
        (Some(0), Some(0))
    );
    assert_eq!(
        (got["spentMicros"].as_i64(), got["spentTokens"].as_i64()),
        (Some(0), Some(0))
    );
    assert_eq!(got["status"], "ok");
}

// go: internal/handlers/dashboard/apikeys_budget_read_test.go::TestGetApiKeyBudgetMeasuredSpend
#[tokio::test]
async fn get_api_key_budget_measured_spend() {
    let (_f, state) = open_state().await;
    let (id, full) = create_key(&state, "Measured Key").await;
    let arm =
        json!({"limitMicros":2_000_000,"budgetPeriod":"total","alertPct":80,"hardCutoff":true});
    assert_eq!(put_key(&state, &id, arm).await.0, 200);
    insert_spend(&state, &full, 0.50, 100, 50);
    let (status, got) = budget(&state, &id).await;
    assert_eq!(status, 200);
    assert_eq!(got["armed"], true);
    assert_eq!(got["spentMicros"], 500_000);
    assert_eq!(got["spentTokens"], 150);
    assert_eq!(got["remainingMicros"], 1_500_000);
    assert_eq!(got["status"], "ok");
    assert_eq!(got["resetAt"], "");
}

// go: internal/handlers/dashboard/apikeys_budget_read_test.go::TestGetApiKeyBudgetPlanInheritance
#[tokio::test]
async fn get_api_key_budget_plan_inheritance() {
    let (_f, state) = open_state().await;
    state
        .repo
        .create_plan(&plan(
            "plan-budget-read",
            "Read Plan",
            json!({"limitMicros":1_000_000,"period":"monthly","alertPct":50}),
        ))
        .unwrap();
    let (id, full) = create_key(&state, "Plan Child Key").await;
    assert_eq!(
        put_key(&state, &id, json!({"planId": "plan-budget-read"}))
            .await
            .0,
        200
    );
    insert_spend(&state, &full, 0.50, 10, 10);
    let (status, got) = budget(&state, &id).await;
    assert_eq!(status, 200);
    assert_eq!(got["armed"], true);
    assert_eq!(got["limitMicros"], 1_000_000);
    assert_eq!(got["remainingMicros"], 500_000);
    assert_eq!(got["status"], "approaching");
    assert_ne!(got["resetAt"], "", "monthly plan must report a roll");
}

// go: internal/handlers/dashboard/apikeys_budget_read_test.go::TestGetApiKeyBudgetHashedSecret
#[tokio::test]
async fn get_api_key_budget_hashed_secret() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "Hashed Key").await;
    state
        .repo
        .hash_api_key_row(&id, "argon2id-verifier", "lookup-hash-123", "sk-6••123")
        .unwrap();
    let arm =
        json!({"limitMicros":1_000_000,"budgetPeriod":"total","alertPct":80,"hardCutoff":true});
    assert_eq!(put_key(&state, &id, arm).await.0, 200);
    let (status, got) = budget(&state, &id).await;
    assert_eq!(status, 200);
    assert!(
        !got["note"].as_str().unwrap_or_default().is_empty(),
        "{got}"
    );
    assert_eq!(got["spentMicros"], 0);
}

// go: internal/handlers/dashboard/apikeys_budget_read_test.go::TestGetApiKeysCarriesPlanId
#[tokio::test]
async fn get_api_keys_carries_plan_id() {
    let (_f, state) = open_state().await;
    state
        .repo
        .create_plan(&plan(
            "plan-list-pin",
            "List Pin Plan",
            json!({"limitMicros":1_000_000}),
        ))
        .unwrap();
    let (id, _) = create_key(&state, "List Pin Key").await;
    assert_eq!(
        put_key(&state, &id, json!({"planId": "plan-list-pin"}))
            .await
            .0,
        200
    );
    assert_eq!(list_one(&state).await["planId"], "plan-list-pin");
}

fn session_plan_body(extra: Value) -> String {
    let mut base = json!({"name": "p"});
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    base.to_string()
}

async fn put_access(state: &crate::ApiState, id: &str, access: Value) -> StatusCode {
    put_key(state, id, json!({"access": access})).await.0
}

// go: internal/handlers/dashboard/apikeys_access_test.go::TestKeyAccessReadFailureIsNotUnrestricted
#[tokio::test]
async fn key_access_read_failure_is_not_unrestricted() {
    let (_f, state) = open_state().await;
    let (id, _) = create_key(&state, "read-failure").await;
    assert_eq!(
        put_access(
            &state,
            &id,
            json!({"restricted": true, "allow": ["gpt-4o"]})
        )
        .await,
        200
    );
    state
        .repo
        .db()
        .with(|c| {
            c.execute("DROP TABLE api_key_model_access", [])
                .map_err(|e| busbar_db::Error::Db(e.to_string()))
                .map(|_| ())
        })
        .unwrap();
    let row = list_one(&state).await;
    assert_eq!(row["access"], json!({"restricted": true, "allow": []}));
}

// go: internal/handlers/dashboard/apikeys_access_test.go::TestKeyAccessReportsThePlanUnion
#[tokio::test]
async fn key_access_reports_the_plan_union() {
    let (_f, state) = open_state().await;
    let (status, created) = call(
        &state,
        "POST",
        "/api/plans",
        Some(&session_plan_body(
            json!({"name":"union-plan","allowedModels":["cc/claude-opus-5"]}),
        )),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let plan_id = created["id"].as_str().unwrap().to_owned();
    let (id, _) = create_key(&state, "plan-union").await;
    assert_eq!(
        put_key(&state, &id, json!({"planId": plan_id})).await.0,
        200
    );
    assert_eq!(
        put_access(
            &state,
            &id,
            json!({"restricted": true, "allow": ["gpt-4o"]})
        )
        .await,
        200
    );
    let models = key_models(&state, &id).await;
    assert_eq!(models["access"]["restricted"], true);
    let mut allow: Vec<&str> = models["access"]["allow"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    allow.sort();
    assert_eq!(allow, ["cc/claude-opus-5", "gpt-4o"]);
    assert_eq!(models["models"], json!([]));
    let list_allow = list_one(&state).await["access"]["allow"].clone();
    let mut list_allow: Vec<String> = list_allow
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    list_allow.sort();
    assert_eq!(list_allow, ["cc/claude-opus-5", "gpt-4o"]);
}

// go: internal/handlers/dashboard/apikeys_access_test.go::TestKeyAccessPatternFromThePlanIsNotEmpty
#[tokio::test]
async fn key_access_pattern_from_the_plan_is_not_empty() {
    let (_f, state) = open_state().await;
    let (status, created) = call(
        &state,
        "POST",
        "/api/plans",
        Some(&session_plan_body(
            json!({"name":"glob-plan","allowedModels":["*"]}),
        )),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let (id, _) = create_key(&state, "plan-glob").await;
    assert_eq!(
        put_key(&state, &id, json!({"planId": created["id"]}))
            .await
            .0,
        200
    );
    assert_eq!(
        put_access(
            &state,
            &id,
            json!({"restricted": true, "allow": ["gpt-4o"]})
        )
        .await,
        200
    );
    let want = json!({"restricted": true, "allow": []});
    assert_eq!(key_models(&state, &id).await["access"], want);
    assert_eq!(list_one(&state).await["access"], want);
}

// go: internal/keikey/apikey_test.go::TestMask
#[test]
fn keikey_mask_keeps_the_plaintext_length_and_cuts_on_characters() {
    for (input, want) in [
        ("", "***"),
        ("short", "***"),
        ("sk-abcdefghijkl", "sk-a•••••••ijkl"),
        ("sk-0123456789abcdef", "sk-0•••••••••••cdef"),
        ("sk-abcdefghijklmnop😀z", "sk-a•••••••••••••op😀z"),
    ] {
        let got = super::super::keys::mask(input);
        assert_eq!(got, want, "{input}");
        if got != "***" {
            assert_eq!(
                got.chars().count(),
                input.chars().count(),
                "mask must not reveal the secret's length"
            );
        }
    }
    assert!(!super::super::keys::mask("sk-0123456789abcdef").contains("12345678"));
}
