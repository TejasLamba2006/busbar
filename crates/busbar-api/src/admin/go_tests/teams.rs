use serde_json::{Value, json};

use super::super::test_support::{call, test_state};

async fn send(
    state: &crate::ApiState,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, Value) {
    let (status, value) = call(state, method, path, body).await;
    (status.as_u16(), value)
}

async fn create_team(state: &crate::ApiState, body: &str) -> (u16, Value) {
    send(state, "POST", "/api/teams", Some(body)).await
}

async fn seed_key(state: &crate::ApiState) -> String {
    let (code, out) = send(
        state,
        "POST",
        "/api/keys",
        Some(r#"{"name":"Handler Key"}"#),
    )
    .await;
    assert_eq!(code, 200, "{out}");
    out["id"].as_str().expect("key id").to_owned()
}

// go: internal/handlers/dashboard/teams_test.go::TestTeamsCreateListAndDuplicates
#[tokio::test]
async fn teams_create_list_and_duplicates() {
    let (_f, state) = test_state();
    let (code, out) = create_team(
        &state,
        r#"{"name":"eng","description":"platform","maxBudgetUsd":30,"budgetDuration":"30d"}"#,
    )
    .await;
    assert_eq!(code, 201, "{out}");
    let team = &out["team"];
    assert_eq!(team["status"], "active");
    assert_eq!(team["maxBudgetUsd"], 30.0);
    assert_eq!(team["budgetDuration"], "30d");
    assert!(!team["budgetResetAt"].is_null());
    assert!(team["archivedAt"].is_null());

    assert_eq!(create_team(&state, r#"{"name":"eng"}"#).await.0, 409);
    assert_eq!(
        create_team(&state, r#"{"name":"ENG"}"#).await.0,
        409,
        "case-insensitive duplicate"
    );
    assert_eq!(create_team(&state, r#"{"name":""}"#).await.0, 400);
    assert_eq!(
        create_team(&state, r#"{"name":"x","maxBudgetUsd":5}"#)
            .await
            .0,
        400,
        "one-sided budget"
    );

    let (code, out) = send(&state, "GET", "/api/teams", None).await;
    assert_eq!(code, 200);
    assert_eq!(out["teams"].as_array().unwrap().len(), 1);
    let (code, out) = send(&state, "GET", "/api/teams?includeKeyOptions=true", None).await;
    assert_eq!(code, 200);
    assert!(out.get("keyOptions").is_some(), "{out}");
}

// go: internal/handlers/dashboard/teams_test.go::TestTeamsUpdateBudgetPresenceRules
#[tokio::test]
async fn teams_update_budget_presence_rules() {
    let (_f, state) = test_state();
    let (_, out) = create_team(&state, r#"{"name":"u"}"#).await;
    let id = out["team"]["id"].as_str().unwrap().to_owned();
    let path = format!("/api/teams/{id}");

    let (code, out) = send(
        &state,
        "PATCH",
        &path,
        Some(r#"{"maxBudgetUsd":10,"budgetDuration":"1d"}"#),
    )
    .await;
    assert_eq!(code, 200, "{out}");
    let reset = out["team"]["budgetResetAt"].as_str().unwrap().to_owned();

    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let (code, out) = send(&state, "PATCH", &path, Some(r#"{"maxBudgetUsd":12}"#)).await;
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["team"]["maxBudgetUsd"], 12.0);
    assert_eq!(
        out["team"]["budgetResetAt"],
        reset.as_str(),
        "edit must keep the reset"
    );

    let (code, out) = send(&state, "PATCH", &path, Some(r#"{"description":"ops"}"#)).await;
    assert_eq!(code, 200);
    assert_eq!(
        out["team"]["maxBudgetUsd"], 12.0,
        "absent budget fields must be untouched"
    );

    let (code, out) = send(
        &state,
        "PATCH",
        &path,
        Some(r#"{"maxBudgetUsd":null,"budgetDuration":null}"#),
    )
    .await;
    assert_eq!(code, 200, "{out}");
    let team = &out["team"];
    assert!(
        team["maxBudgetUsd"].is_null()
            && team["budgetDuration"].is_null()
            && team["budgetResetAt"].is_null(),
        "{team}"
    );

    assert_eq!(
        send(&state, "PATCH", "/api/teams/nope", Some(r#"{"name":"x"}"#))
            .await
            .0,
        404
    );
}

// go: internal/handlers/dashboard/teams_test.go::TestTeamsMembersAndArchive
#[tokio::test]
async fn teams_members_and_archive() {
    let (_f, state) = test_state();
    let (_, out) = create_team(&state, r#"{"name":"m"}"#).await;
    let id = out["team"]["id"].as_str().unwrap().to_owned();
    let (_, out) = create_team(&state, r#"{"name":"m2"}"#).await;
    let id2 = out["team"]["id"].as_str().unwrap().to_owned();
    let key_id = seed_key(&state).await;
    let members = format!("/api/teams/{id}/members");

    let (code, out) = send(
        &state,
        "PUT",
        &members,
        Some(&json!({"apiKeyId": key_id}).to_string()),
    )
    .await;
    assert_eq!(code, 200, "{out}");
    let assignment = out["assignment"].clone();
    assert_eq!(assignment["apiKeyId"], key_id.as_str());
    assert_eq!(assignment["teamId"], id.as_str());
    assert!(assignment["validTo"].is_null());

    let (code, out) = send(&state, "GET", &members, None).await;
    assert_eq!(code, 200);
    let list = out["members"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["apiKeyName"], "Handler Key");
    assert_eq!(list[0]["assignedAt"], assignment["validFrom"]);

    let stale = json!({"apiKeyId": key_id, "expectedTeamId": id2}).to_string();
    assert_eq!(
        send(&state, "PUT", &members, Some(&stale)).await.0,
        409,
        "stale expectation"
    );
    assert_eq!(
        send(
            &state,
            "PUT",
            "/api/teams/nope/members",
            Some(&json!({"apiKeyId": key_id}).to_string())
        )
        .await
        .0,
        404
    );
    assert_eq!(
        send(&state, "PUT", &members, Some(r#"{"apiKeyId":"nope"}"#))
            .await
            .0,
        404
    );

    let unassign = format!("{members}?apiKeyId={key_id}");
    assert_eq!(send(&state, "DELETE", &unassign, None).await.0, 200);
    assert_eq!(
        send(&state, "DELETE", &unassign, None).await.0,
        404,
        "double unassign"
    );

    let history = state.repo.list_api_key_billing_history(&key_id).unwrap();
    assert_eq!(history.len(), 1);
    assert!(
        history[0].valid_to.is_some(),
        "unassigned binding must be closed"
    );
    let (code, out) = send(
        &state,
        "GET",
        &format!("/api/keys/{key_id}/billing-history"),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(out["history"].as_array().unwrap().len(), 1);

    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    assert_eq!(
        send(
            &state,
            "PUT",
            &members,
            Some(&json!({"apiKeyId": key_id}).to_string())
        )
        .await
        .0,
        200,
        "re-assign"
    );
    let (code, out) = send(&state, "DELETE", &format!("/api/teams/{id}"), None).await;
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["team"]["status"], "archived");
    assert!(!out["team"]["archivedAt"].is_null());
    let history = state.repo.list_api_key_billing_history(&key_id).unwrap();
    assert!(
        history.len() == 2 && history[1].valid_to.is_some(),
        "history after archive: {history:?}"
    );
    assert_eq!(send(&state, "GET", "/api/teams", None).await.0, 200);
    let (code, out) = send(&state, "GET", &members, None).await;
    assert!(
        code == 200 && out["members"].as_array().unwrap().is_empty(),
        "{out}"
    );
    assert_eq!(
        send(
            &state,
            "PUT",
            &members,
            Some(&json!({"apiKeyId": key_id}).to_string())
        )
        .await
        .0,
        409,
        "assign to archived"
    );
    let (code, out) = send(&state, "GET", "/api/teams?includeArchived=true", None).await;
    assert!(
        code == 200 && out["teams"].as_array().unwrap().len() == 2,
        "{out}"
    );
}

// go: internal/handlers/dashboard/teams_test.go::TestTeamsBudgetRead
#[tokio::test]
async fn teams_budget_read() {
    let (_f, state) = test_state();
    let (_, out) = create_team(
        &state,
        r#"{"name":"b","maxBudgetUsd":10,"budgetDuration":"30d"}"#,
    )
    .await;
    let id = out["team"]["id"].as_str().unwrap().to_owned();
    let key_id = seed_key(&state).await;
    let path = format!("/api/teams/{id}/budget");

    let (code, out) = send(&state, "GET", &path, None).await;
    assert_eq!(code, 200, "{out}");
    assert!(
        out["armed"] == true && out["status"] == "ok" && out["spentMicros"] == 0,
        "{out}"
    );
    assert!(
        !out["windowStart"].as_str().unwrap().is_empty()
            && !out["resetAt"].as_str().unwrap().is_empty(),
        "{out}"
    );

    let key = state.repo.get_api_key_by_id(&key_id).unwrap().unwrap();
    state
        .repo
        .assign_api_key_billing_team(&key_id, &id)
        .unwrap();
    let stamp = (chrono::Utc::now() + chrono::Duration::seconds(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    state
        .repo
        .db()
        .with(|c| {
            c.execute(
                "INSERT INTO usageHistory (timestamp, apiKey, clientKey, promptTokens, completionTokens, cost, status) VALUES (?, ?, '', 0, 0, 2.5, 'success')",
                rusqlite::params![stamp, key.key],
            )
            .map_err(|e| busbar_db::Error::Db(e.to_string()))
            .map(|_| ())
        })
        .unwrap();
    let (code, out) = send(&state, "GET", &path, None).await;
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["spentMicros"], 2_500_000);
    assert_eq!(out["remainingMicros"], 7_500_000);
    assert_eq!(out["limitMicros"], 10_000_000);
    assert_eq!(out["exceeded"], false);

    let (_, plain) = create_team(&state, r#"{"name":"plain"}"#).await;
    let plain_id = plain["team"]["id"].as_str().unwrap();
    let (code, out) = send(
        &state,
        "GET",
        &format!("/api/teams/{plain_id}/budget"),
        None,
    )
    .await;
    assert!(
        code == 200 && out["armed"] == false && out["status"] == "ok",
        "{out}"
    );
    assert_eq!(
        send(&state, "GET", "/api/teams/nope/budget", None).await.0,
        404
    );
}
