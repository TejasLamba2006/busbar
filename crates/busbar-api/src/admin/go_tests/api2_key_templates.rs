use axum::http::StatusCode;
use serde_json::{Value, json};

use super::super::test_support::{call, test_state};

async fn open_state() -> (tempfile::NamedTempFile, crate::ApiState) {
    let (file, state) = test_state();
    state
        .repo
        .update_settings_raw(json!({"requireLogin": false}).as_object().unwrap())
        .unwrap();
    (file, state)
}

fn policy() -> Value {
    json!({
        "schemaVersion": 1,
        "rateLimit": {"rpm": 10, "tpm": 2000, "rph": 0, "rpd": 0, "concurrency": 2},
        "tokenQuota": 5000, "queueTimeoutMs": 250,
        "budget": {"limitMicros": 1500000, "limitTokens": 100000, "period": "monthly", "alertPct": 90, "hardCutoff": true},
        "contextLimit": 4096, "expiry": {"mode": "none"}, "planId": "", "allowedModels": ["gpt-4*"]
    })
}

async fn create_key(state: &crate::ApiState, name: &str) -> String {
    let (status, body) = call(
        state,
        "POST",
        "/api/keys",
        Some(&json!({"name":name}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["id"].as_str().unwrap().to_owned()
}

async fn put_key(state: &crate::ApiState, id: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    call(
        state,
        "PUT",
        &format!("/api/keys/{id}{uri}"),
        Some(&body.to_string()),
    )
    .await
}

// go: internal/handlers/dashboard/apikeys_keytemplates_test.go::TestKeyTemplatesCreateFromPolicyAndDuplicateConflict
#[tokio::test]
async fn api2_key_templates_create_from_policy_and_duplicate_conflict() {
    let (_file, state) = open_state().await;
    let create = json!({"name":"Reseller tier","description":"standard caps","policy":policy()});
    let (status, body) = call(
        &state,
        "POST",
        "/api/key-templates",
        Some(&create.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["template"]["name"], "Reseller tier");
    assert_eq!(body["warnings"].as_array().unwrap().len(), 0);
    let (status, list) = call(&state, "GET", "/api/key-templates", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["templates"].as_array().unwrap().len(), 1);
    assert_eq!(list["unreadable"].as_array().unwrap().len(), 0);
    let duplicate = json!({"name":"reseller TIER","policy":policy()});
    let (status, body) = call(
        &state,
        "POST",
        "/api/key-templates",
        Some(&duplicate.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "TEMPLATE_NAME_CONFLICT");
    let ambiguous = json!({"name":"Ambiguous","policy":policy(),"fromKeyId":"whatever"});
    assert_eq!(
        call(
            &state,
            "POST",
            "/api/key-templates",
            Some(&ambiguous.to_string())
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

// go: internal/handlers/dashboard/apikeys_keytemplates_test.go::TestKeyTemplatesCreateFromKeySnapshotsPolicy
#[tokio::test]
async fn api2_key_templates_create_from_key_snapshots_policy() {
    let (_file, state) = open_state().await;
    let id = create_key(&state, "Source key").await;
    let data = json!({"rateLimitRpm":10,"rateLimitTpm":2000,"rateLimitRph":100,"rateLimitRpd":500,
        "rateLimitConcurrency":2,"tokenQuota":5000,"queueTimeoutMs":250,"limitMicros":1500000,
        "limitTokens":100000,"budgetPeriod":"monthly","alertPct":90,"hardCutoff":true,
        "contextLimit":4096,"expiresAt":chrono::Utc::now().checked_add_signed(chrono::Duration::hours(2)).unwrap().to_rfc3339()});
    let (status, body) = put_key(&state, &id, "", data).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = put_key(&state, &id, "/models", json!({"models":["gpt-4*"]})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = json!({"name":"From source key","fromKeyId":id});
    let (status, body) = call(
        &state,
        "POST",
        "/api/key-templates",
        Some(&request.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let p = &body["template"]["policy"];
    assert_eq!(p["rateLimit"]["rpm"], 10);
    assert_eq!(p["rateLimit"]["rpd"], 500);
    assert_eq!(p["rateLimit"]["concurrency"], 2);
    assert_eq!(p["tokenQuota"], 5000);
    assert_eq!(p["queueTimeoutMs"], 250);
    assert_eq!(p["budget"]["limitMicros"], 1500000);
    assert_eq!(p["budget"]["period"], "monthly");
    assert_eq!(p["budget"]["hardCutoff"], true);
    assert_eq!(p["contextLimit"], 4096);
    assert_eq!(p["allowedModels"], json!(["gpt-4*"]));
    assert_eq!(p["expiry"]["mode"], "relative");
    let ttl = p["expiry"]["ttlSeconds"].as_i64().unwrap();
    // Counted from the creation of the key, which a slow machine does well before it sets the expiry.
    assert!((7200..=7300).contains(&ttl), "ttlSeconds={ttl}");
    let warning = body["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|warning| warning["code"] == "EXPIRY_CONVERTED_TO_RELATIVE")
        .expect("expiry warning");
    assert_ne!(warning["requiresAcknowledgement"], true);
}

// go: internal/handlers/dashboard/apikeys_keytemplates_test.go::TestKeyTemplatesCreateFromKeyRequiresAcknowledgement
#[tokio::test]
async fn api2_key_templates_create_from_key_requires_acknowledgement() {
    let (_file, state) = open_state().await;
    let id = create_key(&state, "Expired key").await;
    let expired = json!({"expiresAt":chrono::Utc::now().checked_sub_signed(chrono::Duration::hours(1)).unwrap().to_rfc3339()});
    let (status, body) = put_key(&state, &id, "", expired).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = json!({"name":"From expired","fromKeyId":id});
    let (status, body) = call(
        &state,
        "POST",
        "/api/key-templates",
        Some(&request.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "ACKNOWLEDGEMENT_REQUIRED");
    let warnings = body["warnings"].as_array().unwrap();
    for warning in warnings {
        assert_eq!(warning["requiresAcknowledgement"], true);
    }
    let codes: Vec<&str> = warnings
        .iter()
        .filter_map(|warning| warning["code"].as_str())
        .collect();
    assert!(codes.contains(&"KEY_EXPIRED") && codes.contains(&"EXPIRY_NOT_DERIVABLE"));
    let acknowledged = json!({"name":"From expired","fromKeyId":id,"acknowledge":["KEY_EXPIRED","EXPIRY_NOT_DERIVABLE"]});
    assert_eq!(
        call(
            &state,
            "POST",
            "/api/key-templates",
            Some(&acknowledged.to_string())
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let ghost = json!({"name":"Ghost","fromKeyId":"no-such-key"});
    assert_eq!(
        call(
            &state,
            "POST",
            "/api/key-templates",
            Some(&ghost.to_string())
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

// go: internal/handlers/dashboard/apikeys_keytemplates_test.go::TestKeyTemplatesPreviewFromPolicyValidatesAndReportsRefs
#[tokio::test]
async fn api2_key_templates_preview_from_policy_validates_and_reports_refs() {
    let (_file, state) = open_state().await;
    let request = json!({"policy":policy()});
    let (status, body) = call(
        &state,
        "POST",
        "/api/key-templates/preview",
        Some(&request.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["policy"]["rateLimit"]["rpm"], 10);
    assert_eq!(body["warnings"].as_array().unwrap().len(), 0);
    assert_eq!(body["issues"].as_array().unwrap().len(), 0);
    let mut bad = policy();
    bad["rateLimit"] = json!({"rpm":-5,"tpm":0,"rph":0,"rpd":0,"concurrency":0});
    bad["budget"] = json!({"limitMicros":0,"limitTokens":0,"period":"fortnightly","alertPct":90,"hardCutoff":false});
    let (status, body) = call(
        &state,
        "POST",
        "/api/key-templates/preview",
        Some(&json!({"policy":bad}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "VALIDATION_FAILED");
    let paths: Vec<&str> = body["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|issue| issue["path"].as_str())
        .collect();
    assert!(paths.contains(&"policy.rateLimit.rpm") && paths.contains(&"policy.budget.period"));
    let mut stale = policy();
    stale["planId"] = json!("deleted-plan");
    let (status, body) = call(
        &state,
        "POST",
        "/api/key-templates/preview",
        Some(&json!({"policy":stale}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let issues = body["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["path"], "policy.planId");
    assert_eq!(issues[0]["code"], "UNKNOWN_PLAN");
}

// go: internal/handlers/dashboard/apikeys_keytemplates_test.go::TestKeyTemplatesPreviewFromKeyAndUnreadableList
#[tokio::test]
async fn api2_key_templates_preview_from_key_and_unreadable_list() {
    let (_file, state) = open_state().await;
    let id = create_key(&state, "Preview source").await;
    let (status, body) = put_key(&state, &id, "", json!({"rateLimitRpm":7})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = json!({"fromKeyId":id});
    let (status, body) = call(
        &state,
        "POST",
        "/api/key-templates/preview",
        Some(&request.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["policy"]["rateLimit"]["rpm"], 7);
    let (status, _) = call(
        &state,
        "POST",
        "/api/key-templates/preview",
        Some(r#"{"fromKeyId":"ghost"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    state
        .repo
        .create_key_template(&busbar_db::repo::KeyTemplate {
            id: "t-corrupt".into(),
            name: "corrupt".into(),
            description: String::new(),
            policy: "{not json".into(),
            source_key_id: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
        })
        .unwrap();
    let (status, list) = call(&state, "GET", "/api/key-templates", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["templates"].as_array().unwrap().len(), 0);
    assert_eq!(list["unreadable"].as_array().unwrap().len(), 1);
    assert_eq!(list["unreadable"][0]["name"], "corrupt");
}
