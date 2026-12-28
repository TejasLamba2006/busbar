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

async fn send(
    state: &crate::ApiState,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let text = body.map(|b| b.to_string());
    let (status, value) = call(state, method, path, text.as_deref()).await;
    (status.as_u16(), value)
}

// go: internal/handlers/dashboard/plans_test.go::TestPlansCreateListUpdateDelete
#[tokio::test]
async fn plans_create_list_update_delete() {
    let (_f, state) = open_state().await;
    let (status, created) = send(&state, "POST", "/api/plans", Some(json!({
        "name": "Pro", "description": "paid tier", "limitMicros": 5000000, "limitTokens": 1000000,
        "rpmLimit": 120, "tpmLimit": 90000, "concurrencyLimit": 4, "period": "weekly",
        "alertPct": 75, "hardCutoff": true, "allowedModels": ["gpt-4o", "claude-*"],
    }))).await;
    assert_eq!(status, 200, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["hardCutoff"], true);
    assert_eq!(created["rpmLimit"], 120);
    assert_eq!(created["allowedModels"].as_array().unwrap().len(), 2);

    let (status, list) = send(&state, "GET", "/api/plans", None).await;
    assert_eq!(status, 200);
    assert_eq!(
        list["plans"].as_array().unwrap().len(),
        2,
        "default + created: {list}"
    );

    let (status, updated) = send(
        &state,
        "PUT",
        &format!("/api/plans/{id}"),
        Some(json!({"name":"Pro Plus","rpmLimit":300})),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["name"], "Pro Plus");
    assert_eq!(updated["rpmLimit"], 300);
    assert_eq!(updated["tpmLimit"], 90000, "stored value must be preserved");

    assert_eq!(
        send(&state, "DELETE", &format!("/api/plans/{id}"), None)
            .await
            .0,
        200
    );
    assert_eq!(
        send(&state, "GET", &format!("/api/plans/{id}"), None)
            .await
            .0,
        404
    );
}

// go: internal/handlers/dashboard/plans_test.go::TestDeletePlanInUseIsRefused
#[tokio::test]
async fn delete_plan_in_use_is_refused() {
    let (_f, state) = open_state().await;
    let (status, plan) = send(&state, "POST", "/api/plans", Some(json!({"name": "Team"}))).await;
    assert_eq!(status, 200);
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    let (_, key) = send(
        &state,
        "POST",
        "/api/keys",
        Some(json!({"name": "Planned Key"})),
    )
    .await;
    let key_id = key["id"].as_str().unwrap().to_owned();

    let (status, assigned) = send(
        &state,
        "PUT",
        &format!("/api/keys/{key_id}"),
        Some(json!({"planId": plan_id})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(assigned["planId"], plan_id.as_str());

    let (status, keys) = send(&state, "GET", &format!("/api/plans/{plan_id}/keys"), None).await;
    assert_eq!(status, 200);
    assert_eq!(keys["keys"], 1);

    assert_eq!(
        send(&state, "DELETE", &format!("/api/plans/{plan_id}"), None)
            .await
            .0,
        409
    );
    assert_eq!(
        send(
            &state,
            "PUT",
            &format!("/api/keys/{key_id}"),
            Some(json!({"planId": ""}))
        )
        .await
        .0,
        200
    );
    assert_eq!(
        send(&state, "DELETE", &format!("/api/plans/{plan_id}"), None)
            .await
            .0,
        200
    );
}

// go: internal/handlers/dashboard/plans_test.go::TestAssignUnknownPlanIsRefused
#[tokio::test]
async fn assign_unknown_plan_is_refused() {
    let (_f, state) = open_state().await;
    let (_, key) = send(
        &state,
        "POST",
        "/api/keys",
        Some(json!({"name": "Unplanned Key"})),
    )
    .await;
    let id = key["id"].as_str().unwrap();
    assert_eq!(
        send(
            &state,
            "PUT",
            &format!("/api/keys/{id}"),
            Some(json!({"planId": "ghost"}))
        )
        .await
        .0,
        400
    );
}

// go: internal/handlers/dashboard/plans_test.go::TestPlanValidationRejectsBadInput
#[tokio::test]
async fn plan_validation_rejects_bad_input() {
    let (_f, state) = open_state().await;
    for body in [
        json!({"name": "P", "period": "yearly"}),
        json!({"name": "P", "alertPct": 101}),
        json!({"name": "P", "rpmLimit": -1}),
        json!({"rpmLimit": 10}),
    ] {
        assert_eq!(
            send(&state, "POST", "/api/plans", Some(body.clone()))
                .await
                .0,
            400,
            "{body}"
        );
    }
}
