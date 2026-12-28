use std::sync::Arc;

use busbar_db::{Db, repo::Repo, schema};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{headroom_memory::MemoryStore, headroom_server::McpServer};

fn setup() -> (TempDir, Arc<Repo>, McpServer) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("gateway.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    let repo = Arc::new(Repo::new(db));
    let server = McpServer::new(Some(Arc::clone(&repo)), Arc::new(MemoryStore::default()));
    (dir, repo, server)
}

fn call(server: &McpServer, name: &str, arguments: Value) -> Value {
    let body = json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":name,"arguments":arguments}
    })
    .to_string();
    let response = server.handle("POST", body.as_bytes());
    assert!(
        response.error.is_none(),
        "tool {name} error: {:?}",
        response.error
    );
    let result = response.result.expect("tool result");
    let text = result["content"][0]["text"]
        .as_str()
        .expect("text result");
    serde_json::from_str(text).expect("tool JSON payload")
}

// go: internal/headroom/gateway_tools_test.go::TestGatewayListCombos
#[test]
fn gateway_lists_combo_members() {
    let (_dir, repo, server) = setup();
    repo.create_combo(
        "c1",
        "my-combo",
        Some("custom"),
        r#"[{"model":"m-one"},{"model":"m-two"}]"#,
        "",
        "",
    )
    .expect("create combo");
    let entries = call(&server, "gateway_list_combos", json!([]));
    assert_eq!(entries.as_array().map(Vec::len), Some(1));
    assert_eq!(entries[0]["name"], "my-combo");
    assert_eq!(entries[0]["members"], json!(["m-one", "m-two"]));
}

// go: internal/headroom/gateway_tools_test.go::TestGatewayListProvidersSorted
#[test]
fn gateway_lists_active_providers_sorted() {
    let (_dir, repo, server) = setup();
    for provider in ["zeta", "alpha"] {
        repo.create_provider_connection(
            &format!("conn-{provider}"),
            provider,
            "apikey",
            "",
            None,
            &serde_json::from_value(json!({"apiKey":"x"})).expect("provider data"),
        )
        .expect("create provider connection");
    }
    let entries = call(&server, "gateway_list_providers", json!([]));
    assert_eq!(
        entries,
        json!([
            {"provider":"alpha","active":true},
            {"provider":"zeta","active":true}
        ])
    );
}

// go: internal/headroom/gateway_tools_test.go::TestGatewayUsageSummaryNormalizesSince
#[test]
fn gateway_usage_summary_normalizes_local_offset_and_rejects_invalid_cutoff() {
    let (_dir, repo, server) = setup();
    let row = busbar_db::usage::UsageHistoryWrite {
        provider: "openai".into(),
        model: "m-one".into(),
        connection_id: String::new(),
        api_key: String::new(),
        client_key: String::new(),
        endpoint: "/v1/chat".into(),
        prompt_tokens: 10,
        completion_tokens: 5,
        cost: 0.001,
        status: "200".into(),
        tokens: "{}".into(),
        meta: String::new(),
        session_tag: String::new(),
        tags: String::new(),
        api_key_id: String::new(),
    };
    repo.insert_usage_history(&row).expect("insert usage");
    let cutoff = (chrono::Utc::now() - chrono::Duration::hours(1))
        .with_timezone(&chrono::FixedOffset::east_opt(7 * 3600).expect("UTC+7"))
        .to_rfc3339();
    assert!(cutoff.ends_with("+07:00"));
    let entries = call(&server, "gateway_usage_summary", json!({"since":cutoff}));
    assert_eq!(entries.as_array().map(Vec::len), Some(1));
    assert_eq!(entries[0]["provider"], "openai");
    assert_eq!(entries[0]["requests"], 1);
    let body = json!({
        "jsonrpc":"2.0", "id":2, "method":"tools/call",
        "params":{"name":"gateway_usage_summary","arguments":{"since":"not-a-date"}}
    })
    .to_string();
    let response = server.handle("POST", body.as_bytes());
    assert!(response.error.is_some(), "invalid cutoff must be rejected");
}

// go: internal/headroom/gateway_tools_test.go::TestGatewayHealth
#[test]
fn gateway_health_reports_combo_count() {
    let (_dir, repo, server) = setup();
    repo.create_combo("c1", "my-combo", Some("custom"), r#"["m-one"]"#, "", "")
        .expect("create combo");
    let health = call(&server, "gateway_health", json!([]));
    assert_eq!(health["status"], "ok");
    assert_eq!(health["combos"], 1);
}

// go: internal/headroom/gateway_tools_test.go::TestGatewayToolsNilRepo
#[test]
fn gateway_database_tools_report_missing_configuration() {
    let server = McpServer::new(None, Arc::new(MemoryStore::default()));
    for name in [
        "gateway_list_combos",
        "gateway_list_providers",
        "gateway_usage_summary",
    ] {
        let body = json!({
            "jsonrpc":"2.0", "id":1, "method":"tools/call",
            "params":{"name":name,"arguments":{}}
        })
        .to_string();
        let response = server.handle("POST", body.as_bytes());
        let message = response.error.expect("database tool error").message;
        assert!(message.contains("not configured"), "{name}: {message}");
    }
}
