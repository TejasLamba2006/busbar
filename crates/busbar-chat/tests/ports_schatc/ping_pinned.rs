//! Go `ping_m1_test.go` and `pinned_connection_test.go`: a pin names one account and is never redirected.

use busbar_chat::connections::{SelectCtx, canonical_lock_model};
use busbar_db::repo::Obj;
use serde_json::json;

use crate::common::{Fixture, Reply, chat, fixture, spawn_mock};

async fn ping(f: &Fixture, connection: &str) -> u16 {
    busbar_chat::service::handle_ping(
        f.state.clone(),
        "deepseek".into(),
        "deepseek-chat".into(),
        connection.into(),
        chat("deepseek-chat").to_string().into_bytes(),
    )
    .await
    .status()
    .as_u16()
}

// go: internal/handlers/chat/ping_m1_test.go::TestPingDoesNotRedirectToAnotherAccount
#[tokio::test]
async fn a_ping_for_a_disabled_account_is_not_redirected() {
    let healthy = spawn_mock(|_, _| Reply::ok("ok")).await;
    let disabled = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-healthy", 1, &healthy.url);
    f.upstream_conn("deepseek", "conn-disabled", 2, &disabled.url);
    f.repo.set_connection_active("conn-disabled", false).expect("disable");
    assert!(ping(&f, "conn-disabled").await >= 400, "a disabled connection must not report success");
    assert_eq!(healthy.hits(), 0, "the pin must not be redirected to the healthy account");
    assert_eq!(disabled.hits(), 0);
}

// go: internal/handlers/chat/ping_m1_test.go::TestPingStaysOnThePinnedActiveConnection
#[tokio::test]
async fn a_ping_stays_on_the_pinned_active_connection() {
    let other = spawn_mock(|_, _| Reply::ok("ok")).await;
    let pinned = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-other", 1, &other.url);
    f.upstream_conn("deepseek", "conn-pinned", 2, &pinned.url);
    assert_eq!(ping(&f, "conn-pinned").await, 200);
    assert_eq!(pinned.hits(), 1);
    assert_eq!(other.hits(), 0);
}

// go: internal/handlers/chat/ping_m1_test.go::TestPingDoesNotBypassParkedDeadGrant
#[tokio::test]
async fn a_ping_does_not_bypass_a_parked_dead_grant() {
    let dead = spawn_mock(|_, _| Reply::json(401, r#"{"error":"invalid access token"}"#)).await;
    let f = fixture();
    let data = json!({"apiKey": "sk-dead", "baseUrl": dead.url, "allowPrivateNetworking": true,
        "oauthLockedUntil": "2099-01-01T00:00:00Z", "testStatus": "reauth_required"});
    f.insert_conn("deepseek", "conn-dead", 1, &data.to_string());
    assert!(ping(&f, "conn-dead").await >= 400, "a parked dead-grant account must be refused");
    assert_eq!(dead.hits(), 0);
}

fn seed(f: &Fixture, id: &str, priority: i64) {
    let mut data = Obj::new();
    data.insert("apiKey".into(), json!(format!("sk-{id}")));
    f.repo
        .create_provider_connection(id, "pinned-test", "apikey", id, Some(priority), &data)
        .expect("seed connection");
}

fn pick(f: &Fixture, provider: &str, pin: &str, exclude: &[String], model: &str) -> Result<String, String> {
    f.state
        .get_best_connection(provider, pin, exclude, model, &SelectCtx::default())
        .map(|selected| selected.conn.id)
        .map_err(|error| error.to_string())
}

// go: internal/handlers/chat/pinned_connection_test.go::TestGetBestConnection_PinnedConditions
#[test]
fn a_pin_yields_to_disabling_exclusion_and_model_locks() {
    let f = fixture();
    seed(&f, "primary", 1);
    seed(&f, "secondary", 2);

    // 1. An active pin is honoured.
    assert_eq!(pick(&f, "pinned-test", "primary", &[], "").as_deref(), Ok("primary"));

    // 2. Disabling the pinned account moves the request on.
    f.repo.set_connection_active("primary", false).expect("disable");
    assert_eq!(pick(&f, "pinned-test", "primary", &[], "").as_deref(), Ok("secondary"));

    // 3. An explicit exclusion is honoured the same way.
    f.repo.set_connection_active("primary", true).expect("enable");
    assert_eq!(
        pick(&f, "pinned-test", "primary", &["primary".to_owned()], "").as_deref(),
        Ok("secondary")
    );

    // 4. A model lock on the pinned row pushes the request off it too.
    let lock = canonical_lock_model("pinned-test", "test-model");
    f.repo.lock_connection_model("primary", &lock, 300, 0).expect("lock");
    assert_eq!(pick(&f, "pinned-test", "primary", &[], "test-model").as_deref(), Ok("secondary"));
}

// go: internal/handlers/chat/pinned_connection_test.go::TestGetBestConnection_PinnedForeignProviderRejected
#[test]
fn a_pin_owned_by_another_provider_is_rejected() {
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, "http://127.0.0.1:1");
    assert!(pick(&f, "groq", "conn-1", &[], "").is_err(), "provider A's credentials must not reach provider B");
}
