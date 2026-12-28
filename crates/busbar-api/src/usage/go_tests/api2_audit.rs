use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use busbar_policy::audit::{Config, NewEvent, Recorder, derive_key};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tower::ServiceExt;

use super::super::test_support::state;

struct ManagedRecorder<'a>(&'a Arc<busbar_db::repo::Repo>);
impl Drop for ManagedRecorder<'_> {
    fn drop(&mut self) {
        self.0.set_audit_recorder(false).unwrap();
    }
}

fn attach_recorder(state: &crate::ApiState) -> (Arc<Recorder>, ManagedRecorder<'_>) {
    busbar_db::schema::ensure_policy_tables(&state.db).unwrap();
    state
        .repo
        .set_audit_chain_key(&derive_key(b"test-master-key"))
        .unwrap();
    state.repo.set_audit_recorder(true).unwrap();
    let rec = Arc::new(Recorder::new(
        Arc::new(busbar_db::repo::AuditStore(state.repo.clone())),
        None,
        Config {
            key: derive_key(b"test-master-key"),
            instance_id: "api2-test-chain".into(),
            default_tenant_id: busbar_db::repo::AUDIT_TENANT.into(),
            ..Default::default()
        },
    ));
    state.repo.set_audit_writer(Some(rec.clone())).unwrap();
    (rec, ManagedRecorder(&state.repo))
}

async fn get(state: &crate::ApiState, uri: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = crate::routes()
        .dashboard
        .with_state(state.clone())
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    (
        parts.status,
        parts.headers,
        to_bytes(body, usize::MAX).await.unwrap().to_vec(),
    )
}

fn entry(action: &str, route: &str, target: &str) -> busbar_policy::audit::Entry {
    busbar_policy::audit::to_entry(
        NewEvent {
            action: action.into(),
            actor_id: "operator".into(),
            actor_type: "dashboard".into(),
            resource_id: target.into(),
            resource_type: action.split('.').next().unwrap_or_default().into(),
            outcome: "success".into(),
            method: "POST".into(),
            route: route.into(),
            status_code: 200,
            details: [("fields".into(), "[\\\"name\\\"]".into())].into(),
            ..Default::default()
        },
        busbar_db::repo::AUDIT_TENANT,
    )
}

fn insert_entries(state: &crate::ApiState, actions: &[(&str, &str, &str)]) {
    let key = state.repo.audit_chain_key().unwrap().unwrap();
    let mut previous = String::new();
    let entries = actions
        .iter()
        .enumerate()
        .map(|(index, (action, route, target))| {
            let mut row = entry(action, route, target);
            row.id = format!("api2-{index}");
            row.chain_id = "seed-chain".into();
            row.chain_seq = index as i64 + 1;
            row.prev_hash = previous.clone();
            row.hash = busbar_policy::audit::entry_hash(&key, &row);
            previous = row.hash.clone();
            row
        })
        .collect::<Vec<_>>();
    state.repo.audit().batch_insert(&entries).unwrap();
}

// go: internal/handlers/dashboard/audit_test.go::TestAuditMiddlewareRecordsMutation
#[tokio::test]
async fn api2_audit_mutation_storage_and_verify() {
    let (_dir, state) = state();
    let (recorder, _guard) = attach_recorder(&state);
    recorder.record(NewEvent {
        actor_id: "operator".into(),
        actor_type: "dashboard".into(),
        action: "connections.create".into(),
        resource_id: "conn_abc".into(),
        resource_type: "connections".into(),
        outcome: "success".into(),
        method: "POST".into(),
        route: "/api/connections".into(),
        status_code: 200,
        details: [("fields".into(), "[\\\"name\\\",\\\"data\\\"]".into())].into(),
        ..Default::default()
    });
    recorder.flush(Duration::from_secs(2));
    let (status, _, bytes) = get(&state, "/api/audit").await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["entries"][0]["action"], "connections.create");
    assert_eq!(body["entries"][0]["resourceId"], "conn_abc");
    assert_eq!(body["entries"][0]["method"], "POST");
    assert_eq!(body["entries"][0]["route"], "/api/connections");
    let (status, _, bytes) = get(&state, "/api/audit/verify").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["ok"], true);
    recorder.stop(Duration::from_secs(1));
}

// go: internal/handlers/dashboard/audit_test.go::TestAuditMiddlewareSkipsPlainGET
#[tokio::test]
async fn audit_routes_record_key_and_settings_changes_without_secrets() {
    let (_dir, state) = state();
    let (recorder, _guard) = attach_recorder(&state);
    let app = crate::routes().dashboard.with_state(state.clone());

    let created = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/keys")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"id":"audit-key","key":"secret-never-audit","name":"Audit key"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    let removed = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/keys/audit-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::OK);
    let settings = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/settings")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"theme":"dark","webhookSecret":"settings-secret-never-audit"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(settings.status(), StatusCode::OK);

    recorder.flush(Duration::from_secs(2));
    let rows = state
        .repo
        .audit()
        .list(&busbar_db::repo::AuditFilter {
            limit: 100,
            ..Default::default()
        })
        .unwrap();
    for action in ["keys.create", "keys.delete", "settings.update"] {
        let row = rows.iter().find(|row| row.event.action == action).unwrap();
        assert_eq!(
            row.event.http_route,
            match action {
                "keys.create" => "/api/keys",
                "keys.delete" => "/api/keys/{id}",
                _ => "/api/settings",
            }
        );
        assert!(!row.event.detail.to_string().contains("secret-never-audit"));
        assert!(
            !row.event
                .detail
                .to_string()
                .contains("settings-secret-never-audit")
        );
    }
    let (status, _, verified) = get(&state, "/api/audit/verify").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&verified).unwrap()["ok"],
        true
    );
    recorder.stop(Duration::from_secs(1));
}

#[tokio::test]
async fn api2_audit_middleware_skips_plain_get() {
    let (_dir, state) = state();
    let (_recorder, _guard) = attach_recorder(&state);
    insert_entries(&state, &[("usage.export", "/api/usage/export", "usage")]);
    let before = state
        .repo
        .audit()
        .list(&busbar_db::repo::AuditFilter {
            limit: 100,
            ..Default::default()
        })
        .unwrap()
        .len();
    let (status, _, _) = get(&state, "/api/audit").await;
    assert_eq!(status, StatusCode::OK);
    let after = state
        .repo
        .audit()
        .list(&busbar_db::repo::AuditFilter {
            limit: 100,
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(after, before);
}
// go: internal/handlers/dashboard/audit_test.go::TestAuditListFilters
#[tokio::test]
async fn api2_audit_list_filters() {
    let (_dir, state) = state();
    let (recorder, _guard) = attach_recorder(&state);
    insert_entries(
        &state,
        &[
            ("connections.create", "/api/connections", "conn_1"),
            ("plans.create", "/api/plans", "plan_1"),
        ],
    );
    let (status, _, bytes) = get(&state, "/api/audit?action=plans.*").await;
    assert_eq!(status, StatusCode::OK);
    let listed: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(listed["entries"].as_array().unwrap().len(), 1);
    assert_eq!(listed["entries"][0]["action"], "plans.create");
    recorder.stop(Duration::from_secs(1));
}

// go: internal/handlers/dashboard/audit_test.go::TestAuditExportEndpoint
#[tokio::test]
async fn api2_audit_export_endpoint() {
    let (_dir, state) = state();
    let (recorder, _guard) = attach_recorder(&state);
    insert_entries(
        &state,
        &[
            ("connections.create", "/api/connections", "conn_1"),
            ("plans.create", "/api/plans", "plan_1"),
        ],
    );
    let (status, headers, bytes) = get(&state, "/api/audit/export").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[axum::http::header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .contains("ndjson")
    );
    let rows: Vec<Value> = String::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row["action"] == "connections.create"));
    assert!(rows.iter().any(|row| row["action"] == "plans.create"));
    recorder.stop(Duration::from_secs(1));
}

// go: internal/handlers/dashboard/audit_test.go::TestAuditVerifyEndpoint
#[tokio::test]
async fn api2_audit_verify_endpoint() {
    let (_dir, state) = state();
    let (recorder, _guard) = attach_recorder(&state);
    recorder.record(NewEvent {
        action: "connections.create".into(),
        resource_id: "conn_1".into(),
        actor_type: "dashboard".into(),
        outcome: "success".into(),
        ..Default::default()
    });
    recorder.flush(Duration::from_secs(2));
    let (status, _, bytes) = get(&state, "/api/audit/verify").await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["ok"], true);
    assert!(body["entries"].as_i64().unwrap() >= 1);
    recorder.stop(Duration::from_secs(1));
}

// go: internal/handlers/dashboard/audit_test.go::TestAuditVerifyDisabled
#[tokio::test]
async fn api2_audit_verify_disabled() {
    let (_dir, state) = state();
    let (status, _, _) = get(&state, "/api/audit/verify").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

// go: internal/handlers/dashboard/audit_test.go::TestAuditStatusEndpoint
#[tokio::test]
async fn api2_audit_status_endpoint() {
    let (_dir, state) = state();
    let (_recorder, _guard) = attach_recorder(&state);
    let (status, _, bytes) = get(&state, "/api/audit/status").await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["stats"]["enabled"], true);
    assert!(
        body["stats"]
            .get("chain_id")
            .is_none_or(|id| !id.as_str().unwrap_or_default().is_empty())
    );
}
