//! Codex re-probe when every account is parked (Go `probeCodexQuotaUnblocks`) and the custom JSON
//! combo member that ends the turn (Go `isCustomJSONConn`), through the real routes.
//!
//! The quota cache and its 30s refresh floor are process-wide, so each test uses its own ids.

mod common;

use axum::http::StatusCode;
use common::{Fixture, Reply, call, chat, fixture, spawn_mock};
use busbar_chat::codex_quota_block::{block_codex_connection_until, is_codex_connection_exhausted};
use busbar_chat::codexquota::Endpoints;
use busbar_db::repo::Obj;
use serde_json::{Value, json};

fn obj(value: Value) -> Obj {
    serde_json::from_value(value).expect("object")
}

fn codex_conn(f: &Fixture, id: &str, priority: i64, url: &str) {
    f.insert_conn(
        "codex",
        id,
        priority,
        &json!({"apiKey": format!("sk-{id}"), "baseUrl": url, "allowPrivateNetworking": true}).to_string(),
    );
}

fn usage(limit_reached: bool, used: u32) -> String {
    let reset = chrono::Utc::now().timestamp() + 3 * 3600;
    json!({"plan_type":"plus","rate_limit":{"limit_reached":limit_reached,
        "primary_window":{"used_percent":used,"reset_at":reset},
        "secondary_window":{"used_percent":used,"reset_at":reset}}})
    .to_string()
}

#[tokio::test]
async fn all_parked_codex_accounts_are_reprobed_before_being_refused() {
    let wham = spawn_mock(|_, _| Reply::json(200, &usage(false, 10))).await;
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    let mut f = fixture();
    f.state = f.state.clone().with_codex_quota_endpoints(Endpoints {
        usage: wham.url.clone(),
        ..Endpoints::default()
    });
    codex_conn(&f, "cx-lifted-1", 1, &upstream.url);
    codex_conn(&f, "cx-lifted-2", 2, &upstream.url);
    for id in ["cx-lifted-1", "cx-lifted-2"] {
        block_codex_connection_until(id, chrono::Utc::now() + chrono::Duration::hours(2));
        assert!(is_codex_connection_exhausted(id));
    }

    // The reset happened out of band (a reset credit): wham says the limit is lifted.
    let (_, _, body) = call(&f.app(), "/chat/completions", &chat("codex/gpt-6.3-astra")).await;
    assert!(wham.hits() >= 1, "wham/usage was re-read: {body}");
    assert!(!is_codex_connection_exhausted("cx-lifted-1"), "the probe released the account");
    // The mock is not a Codex event stream, so the walk may try both released accounts.
    assert!(upstream.hits() >= 1, "a released account was dialled: {body}");
}

#[tokio::test]
async fn a_probe_that_still_reads_exhausted_keeps_every_account_parked() {
    let wham = spawn_mock(|_, _| Reply::json(200, &usage(true, 100))).await;
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    let mut f = fixture();
    f.state = f.state.clone().with_codex_quota_endpoints(Endpoints {
        usage: wham.url.clone(),
        ..Endpoints::default()
    });
    codex_conn(&f, "cx-spent", 1, &upstream.url);
    block_codex_connection_until("cx-spent", chrono::Utc::now() + chrono::Duration::hours(2));

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("codex/gpt-6.3-astra")).await;
    assert_ne!(status, StatusCode::OK, "{body}");
    assert!(wham.hits() >= 1);
    assert!(is_codex_connection_exhausted("cx-spent"));
    assert_eq!(upstream.hits(), 0, "a parked account is not spent on a request");
}

fn custom_json_node(f: &Fixture, url: &str) {
    f.repo
        .create_provider_node(
            "openai-compatible-cj",
            Some("openai-compatible"),
            Some("openai-compatible-cj"),
            &obj(json!({"prefix":"cj","apiType":"custom-json","baseUrl":url})),
        )
        .expect("node");
    f.insert_conn(
        "openai-compatible-cj",
        "conn-cj",
        1,
        &json!({
            "apiKey": "sk-cj", "baseUrl": url, "allowPrivateNetworking": true,
            "providerSpecificData": {"apiType": "custom-json", "baseUrl": url,
                "customJson": {"responsePath": "answer"}}
        })
        .to_string(),
    );
}

#[tokio::test]
async fn a_failing_custom_json_member_ends_the_combo_turn() {
    let business = spawn_mock(|_, _| Reply::json(503, r#"{"error":"business backend down"}"#)).await;
    let next = spawn_mock(|_, _| Reply::ok("from-next-member")).await;
    let f = fixture();
    f.exec("DELETE FROM providerConnections", vec![]);
    custom_json_node(&f, &business.url);
    f.upstream_conn("deepseek", "conn-ds", 1, &next.url);
    f.combo("cj-combo", &["cj/orders", "deepseek/deepseek-chat"], "fallback");

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("cj-combo")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(business.hits(), 1);
    assert_eq!(next.hits(), 0, "the business call may not be repeated through another member");
}

#[tokio::test]
async fn a_failing_plain_member_still_falls_through_to_the_next() {
    let flaky = spawn_mock(|_, _| Reply::json(503, r#"{"error":{"message":"down"}}"#)).await;
    let next = spawn_mock(|_, _| Reply::ok("from-next-member")).await;
    let f = fixture();
    f.exec("DELETE FROM providerConnections", vec![]);
    f.upstream_conn("openai", "conn-oa", 1, &flaky.url);
    f.upstream_conn("deepseek", "conn-ds", 1, &next.url);
    f.combo("plain-combo", &["openai/gpt-4o", "deepseek/deepseek-chat"], "fallback");

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("plain-combo")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(next.hits(), 1);
}
