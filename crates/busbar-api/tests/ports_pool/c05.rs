//! Batch of ported Go tests.

use std::{net::SocketAddr, sync::atomic::{AtomicUsize, Ordering}, sync::Arc};

use axum::{extract::ConnectInfo, http::StatusCode};
use serde_json::{Value, json};

use super::support::{self, Group};

async fn call(state: &busbar_api::ApiState, method: &str, uri: &str, body: Option<&str>) -> (StatusCode, Value) {
    let response = support::call(state, method, uri, body).await;
    (response.status, response.json())
}

async fn local_call(state: &busbar_api::ApiState, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
    let mut request = support::request(method, uri, Some(body));
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 3456))));
    let response = support::send(state, Group::Dashboard, request).await;
    (response.status, response.json())
}

fn add_connection(state: &busbar_api::ApiState, id: &str, provider: &str, name: &str) {
    state.repo.create_provider_connection(id, provider, "oauth", name, None, &busbar_db::repo::Obj::new()).unwrap();
}

// go: internal/handlers/dashboard/connections_expiry_test.go::TestHandleGetConnectionExpirationsSummary
#[tokio::test]
async fn connection_expirations_summary_matches_dashboard_contract() {
    let (_file, state) = support::state();
    let now = chrono::Utc::now();
    for (id, expiry, note) in [
        ("c-expired", Some("2020-01-01T00:00:00Z".to_owned()), Some("Membership expired, needs re-auth on dashboard")),
        ("c-soon", Some((now + chrono::Duration::days(2)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)), None),
        ("c-active", Some((now + chrono::Duration::days(30)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)), None),
        ("c-unknown", None, None),
    ] {
        add_connection(&state, id, "claude", if id == "c-expired" { "Claude Pro" } else { id });
        state.repo.update_connection_expiry(id, &busbar_db::repo::ConnectionExpiryUpdate {
            expiry_type: (id == "c-expired").then(|| busbar_db::repo::EXPIRY_TYPE_OAUTH_TOKEN.to_owned()),
            expires_at: expiry,
            note: note.map(str::to_owned),
            ..Default::default()
        }).unwrap();
    }
    let (status, body) = call(&state, "GET", "/api/connections/expiration", None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows.iter().map(|row| row["connectionId"].as_str().unwrap()).collect::<Vec<_>>(), ["c-expired", "c-soon", "c-active", "c-unknown"]);
    for key in ["connectionId", "provider", "connectionName", "expiresAt", "expiryType", "alertDays", "lastChecked", "status", "note"] {
        assert!(rows[0].get(key).is_some(), "missing {key}: {}", rows[0]);
    }
    assert_eq!(rows[0]["connectionName"], "Claude Pro");
    assert_eq!(rows[0]["status"], "expired");
    assert_eq!(rows[0]["expiryType"], "oauth_token");
    assert_eq!(rows[0]["note"], "Membership expired, needs re-auth on dashboard");
    assert_eq!(rows[1]["status"], "expiring_soon");
    assert_eq!(rows[1]["alertDays"], 7);
    assert_eq!(rows[2]["status"], "active");
    assert_eq!(rows[3]["status"], "unknown");
    assert!(rows[3]["expiresAt"].is_null());
    for (key, count) in [("total", 4), ("active", 1), ("expiringSoon", 1), ("expired", 1), ("unknown", 1)] {
        assert_eq!(body["summary"][key], count);
    }
    assert_eq!(body["summary"]["nextExpiration"]["connectionId"], "c-soon");
}

// go: internal/handlers/dashboard/connections_expiry_test.go::TestHandleUpdateConnectionExpiryFields
#[tokio::test]
async fn connection_expiry_fields_update_and_round_trip() {
    let (_file, state) = support::state();
    add_connection(&state, "c-put", "claude", "Claude Pro");
    let future = (chrono::Utc::now() + chrono::Duration::days(40)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let (status, _) = call(&state, "PUT", "/api/connections/c-put", Some(&json!({"expiryType":"subscription","expiresAt":future,"alertDays":30,"note":"team seat"}).to_string())).await;
    assert_eq!(status, StatusCode::OK);
    let (status, listed) = call(&state, "GET", "/api/connections", None).await;
    assert_eq!(status, StatusCode::OK);
    let row = listed.as_array().unwrap().iter().find(|row| row["id"] == "c-put").unwrap();
    assert_eq!(row["expiryType"], "subscription");
    assert_eq!(row["alertDays"], 30);
    assert_eq!(row["note"], "team seat");
    assert_eq!(row["expiresAt"], future);
    assert_eq!(row["expiryStatus"], "active");

    assert_eq!(call(&state, "PUT", "/api/connections/c-put", Some(r#"{"name":"Renamed"}"#)).await.0, StatusCode::OK);
    let (_, rows) = call(&state, "GET", "/api/connections/expiration", None).await;
    assert_eq!(rows["rows"][0]["note"], "team seat");
    assert_eq!(rows["rows"][0]["expiryType"], "subscription");
    assert_eq!(call(&state, "PUT", "/api/connections/c-put", Some(r#"{"note":""}"#)).await.0, StatusCode::OK);
    let (_, rows) = call(&state, "GET", "/api/connections/expiration", None).await;
    assert!(rows["rows"][0]["note"].is_null());
    assert_eq!(call(&state, "PUT", "/api/connections/c-put", Some(r#"{"isActive":true,"note":"after re-enable"}"#)).await.0, StatusCode::OK);
    let (_, rows) = call(&state, "GET", "/api/connections/expiration", None).await;
    assert_eq!(rows["rows"][0]["note"], "after re-enable");
}

// go: internal/handlers/dashboard/connections_expiry_test.go::TestHandleUpdateConnectionExpiryRefusals
#[tokio::test]
async fn connection_expiry_refusals_name_field_and_unknown_id() {
    let (_file, state) = support::state();
    add_connection(&state, "c-bad", "claude", "Claude Pro");
    for (body, field) in [
        (json!({"expiryType":"gold"}), "expiryType"),
        (json!({"expiryType":"OAUTH_TOKEN"}), "expiryType"),
        (json!({"expiresAt":"next tuesday"}), "expiresAt"),
        (json!({"alertDays":-1}), "alertDays"),
        (json!({"alertDays":366}), "alertDays"),
        (json!({"note":"a".repeat(501)}), "note"),
    ] {
        let (status, result) = call(&state, "PUT", "/api/connections/c-bad", Some(&body.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(result["error"].as_str().unwrap().contains(field), "{result}");
    }
    assert_eq!(call(&state, "PUT", "/api/connections/no-such-conn", Some(r#"{"note":"x"}"#)).await.0, StatusCode::NOT_FOUND);
}

// go: internal/handlers/dashboard/connections_expiry_test.go::TestProbeStampsExpiryLastChecked
#[tokio::test]
async fn connection_probe_stamps_expiry_last_checked() {
    let (_file, state) = support::state();
    state.repo.create_provider_connection("c-probe", "cursor", "oauth", "Claude", None, &busbar_db::repo::Obj::from_iter([("accessToken".into(), json!("token"))])).unwrap();
    let before = state.repo.get_provider_connection_by_id("c-probe").unwrap().unwrap();
    assert!(before.last_checked.is_none());
    let (status, body) = call(&state, "POST", "/api/providers/c-probe/test", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = state.repo.get_provider_connection_by_id("c-probe").unwrap().unwrap();
    let checked = after.last_checked.unwrap();
    assert!(!checked.is_empty());
    assert!(chrono::DateTime::parse_from_rfc3339(&checked).is_ok(), "{checked}");
}

fn custom_node_body(base_url: &str, custom_json: Value) -> String {
    json!({"type":"openai-compatible","apiType":"custom-json","name":"Custom API","prefix":"pool-c05","urlSuffix":"pool-c05","baseUrl":base_url,"customJson":custom_json}).to_string()
}

async fn create_custom_node(state: &busbar_api::ApiState, base_url: &str, custom_json: Value) -> (StatusCode, Value) {
    local_call(state, "POST", "/api/provider-nodes", &custom_node_body(base_url, custom_json)).await
}

// go: internal/handlers/dashboard/custom_json_test.go::TestCustomJSONNode_PersistsTemplateAndCopiesItToConnections
#[tokio::test]
async fn custom_json_node_persists_and_copies_template() {
    let (_file, state) = support::state();
    let config = json!({"requestTemplate":{"project_id":"{{prompt}}"},"responsePath":"data.answer","authType":"none","script":"x"});
    let (status, body) = create_custom_node(&state, "https://api.example.com/generate", config).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let node = &body["node"];
    assert!(node["id"].as_str().unwrap().starts_with("openai-compatible-custom-json-"));
    assert_eq!(node["customJson"]["responsePath"], "data.answer");
    assert_eq!(node["customJson"]["authType"], "none");
    assert!(node["customJson"].get("script").is_none());
    let id = node["id"].as_str().unwrap();
    let connection = json!({"provider":id,"name":"local","providerSpecificData":{"customJson":{"authType":"bearer","responsePath":"$"}}}).to_string();
    let (status, created) = call(&state, "POST", "/api/connections", Some(&connection)).await;
    assert!(matches!(status, StatusCode::CREATED | StatusCode::OK), "{status}: {created}");
    let connections = state.repo.get_provider_connections(id, false).unwrap();
    assert_eq!(connections.len(), 1);
    let stored: Value = serde_json::from_str(&connections[0].data).unwrap();
    assert_eq!(stored["providerSpecificData"]["apiType"], "custom-json");
    assert_eq!(stored["providerSpecificData"]["customJson"]["responsePath"], "data.answer");
    assert_eq!(stored["providerSpecificData"]["customJson"]["authType"], "none");
    let (_, list) = call(&state, "GET", "/api/provider-nodes", None).await;
    assert!(list["nodes"].as_array().unwrap().iter().any(|item| item["id"] == id && item.get("customJson").is_some()));
}

// go: internal/handlers/dashboard/custom_json_test.go::TestCustomJSONNode_RejectsInvalidTemplateWithoutMutating
#[tokio::test]
async fn custom_json_node_rejects_invalid_template_without_mutating() {
    let (_file, state) = support::state();
    let (status, _) = create_custom_node(&state, "https://a.example.com/x", json!({"requestTemplate":[]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, node) = create_custom_node(&state, "https://api.example.com/generate", json!({"requestTemplate":{"project_id":"{{prompt}}"},"responsePath":"data.answer","authType":"none"})).await;
    assert_eq!(status, StatusCode::CREATED, "{node}");
    let id = node["node"]["id"].as_str().unwrap();
    let invalid = json!({"name":"Custom API","prefix":"pool-c05","apiType":"custom-json","baseUrl":"https://api.example.com/generate","customJson":{"responsePath":"__proto__","requestTemplate":{}}}).to_string();
    let (status, result) = local_call(&state, "PUT", &format!("/api/provider-nodes/{id}"), &invalid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{result}");
    let stored = state.repo.get_provider_node_by_id(id).unwrap().unwrap();
    assert_eq!(stored.data["customJson"]["responsePath"], "data.answer");
}

// go: internal/handlers/dashboard/custom_json_test.go::TestCustomJSONNode_UpdateSyncsConnectionsAndSwitchBackDropsTemplate
#[tokio::test]
async fn custom_json_node_update_syncs_and_switch_back_drops_template() {
    let (_file, state) = support::state();
    let (status, node) = create_custom_node(&state, "https://api.example.com/generate", json!({"requestTemplate":{"project_id":"{{prompt}}"},"responsePath":"data.answer","authType":"none"})).await;
    assert_eq!(status, StatusCode::CREATED, "{node}");
    let id = node["node"]["id"].as_str().unwrap();
    for name in ["one", "two"] {
        let (status, out) = call(&state, "POST", "/api/connections", Some(&json!({"provider":id,"name":name}).to_string())).await;
        assert!(status.is_success(), "{status}: {out}");
    }
    let changed = json!({"name":"Custom API","prefix":"pool-c05","apiType":"custom-json","baseUrl":"https://api.example.com/v2/run","customJson":{"requestTemplate":{"question":"{{prompt}}"},"responsePath":"result","authType":"none"}}).to_string();
    assert_eq!(local_call(&state, "PUT", &format!("/api/provider-nodes/{id}"), &changed).await.0, StatusCode::OK);
    for connection in state.repo.get_provider_connections(id, false).unwrap() {
        let data: Value = serde_json::from_str(&connection.data).unwrap();
        assert_eq!(data["providerSpecificData"]["baseUrl"], "https://api.example.com/v2/run");
        assert_eq!(data["providerSpecificData"]["customJson"]["responsePath"], "result");
    }
    let back = json!({"name":"Custom API","prefix":"pool-c05","apiType":"chat","baseUrl":"https://api.example.com/v1"}).to_string();
    assert_eq!(local_call(&state, "PUT", &format!("/api/provider-nodes/{id}"), &back).await.0, StatusCode::OK);
    for connection in state.repo.get_provider_connections(id, false).unwrap() {
        let data: Value = serde_json::from_str(&connection.data).unwrap();
        assert_eq!(data["providerSpecificData"]["apiType"], "chat");
        assert!(data["providerSpecificData"].get("customJson").is_none());
    }
}

fn loopback_server(status: StatusCode, body: &'static str) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = axum::Router::new().fallback(move || {
        let count = count.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            (status, body)
        }
    });
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    (format!("http://{address}/generate"), calls, task)
}

// go: internal/handlers/dashboard/custom_json_test.go::TestCustomJSONConnection_ValidateOnlyNeverCallsEndpoint
#[tokio::test]
async fn custom_json_validate_only_skips_endpoint_then_explicit_test_calls_it_once() {
    let (_file, state) = support::state();
    let (url, calls, server) = loopback_server(StatusCode::OK, r#"{"data":{"answer":"OK"}}"#);
    let (_, node) = create_custom_node(&state, &url, json!({"requestTemplate":{"project_id":"{{prompt}}"},"responsePath":"data.answer","authType":"none"})).await;
    let id = node["node"]["id"].as_str().unwrap();
    let (status, valid) = call(&state, "POST", "/api/providers/validate", Some(&json!({"provider":id,"validateOnly":true}).to_string())).await;
    assert_eq!(status, StatusCode::OK, "{valid}");
    assert_eq!(valid["valid"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (status, tested) = call(&state, "POST", "/api/providers/validate", Some(&json!({"provider":id}).to_string())).await;
    assert_eq!(status, StatusCode::OK, "{tested}");
    assert_eq!(tested["valid"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

// go: internal/handlers/dashboard/custom_json_test.go::TestValidateProviderNode_CustomJSONProbe
#[tokio::test]
async fn custom_json_node_validation_matches_mapped_unmapped_and_error_responses() {
    for (upstream_status, reply, expected) in [
        (StatusCode::OK, r#"{"data":{"answer":"pong"}}"#, true),
        (StatusCode::OK, r#"{"other":1}"#, false),
        (StatusCode::BAD_GATEWAY, r#"{"error":"down"}"#, false),
    ] {
        let (_file, state) = support::state();
        let (url, calls, server) = loopback_server(upstream_status, reply);
        let request = json!({"apiType":"custom-json","baseUrl":url,"apiKey":"","customJson":{"authType":"none","responsePath":"data.answer"}}).to_string();
        let (status, result) = local_call(&state, "POST", "/api/provider-nodes/validate", &request).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["valid"], expected, "{result}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        server.abort();
    }
}

// go: internal/handlers/dashboard/custom_json_test.go::TestValidateProviderNode_CustomJSONProbeIsNotReplayed
#[tokio::test]
async fn custom_json_node_validation_does_not_replay_for_plain_text_403() {
    let (_file, state) = support::state();
    let (url, calls, server) = loopback_server(StatusCode::FORBIDDEN, "forbidden");
    let request = json!({"apiType":"custom-json","baseUrl":url,"apiKey":"","customJson":{"authType":"none","responsePath":"answer"}}).to_string();
    let (status, result) = local_call(&state, "POST", "/api/provider-nodes/validate", &request).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["valid"], false);
    assert!(result["error"].as_str().unwrap().contains("(403)"), "{result}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}
