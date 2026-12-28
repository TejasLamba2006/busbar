mod common;

use chrono::Duration as ChronoDuration;
use common::{Reply, call, chat, fixture, iso_in, spawn_mock};
use busbar_chat::connections::{SelectCtx, connection_model_blocked};
use busbar_db::repo::ProviderConnection;
use serde_json::{Value, json};

fn flagged_data(url: Option<&str>, ignore: bool, model_lock: Option<&str>) -> String {
    let mut data = json!({"apiKey": "sk-test-deepseek-key", "ignoreRateLimit": ignore});
    if let Some(url) = url {
        data["baseUrl"] = json!(url);
        data["allowPrivateNetworking"] = json!(true);
    }
    if let Some(until) = model_lock {
        data["modelLock_deepseek-chat"] = json!(until);
    }
    data.to_string()
}

fn selected_id(f: &common::Fixture) -> String {
    f.state
        .get_best_connection("deepseek", "", &[], "deepseek-chat", &SelectCtx::default())
        .expect("connection remains selectable")
        .conn
        .id
}

// go: internal/handlers/chat/rate_limit_bypass_combo_test.go::TestComboLockRetryable_IgnoreRateLimitSkipsAccountPark
#[tokio::test]
async fn combo_retryable_429_skips_park_for_flagged_connection() {
    let upstream =
        spawn_mock(|_, _| Reply::json(429, r#"{"error":{"message":"rate limited"}}"#)).await;
    let f = fixture();
    f.insert_conn(
        "deepseek",
        "conn-flagged",
        1,
        &flagged_data(Some(&upstream.url), true, None),
    );
    f.combo(
        "rate-limit-bypass",
        &["deepseek/deepseek-chat", "deepseek/deepseek-reasoner"],
        "fallback",
    );

    call(&f.app(), "/chat/completions", &chat("rate-limit-bypass")).await;

    let data: Value =
        serde_json::from_str(&f.connection_data("conn-flagged")).expect("connection data");
    assert!(data.get("rateLimitedUntil").is_none_or(Value::is_null));
    assert!(
        !f.repo
            .is_connection_model_locked("conn-flagged", "deepseek-chat")
            .expect("model lock")
    );
    assert_eq!(
        upstream.hits(),
        1,
        "excluded account must not retry during this combo pass"
    );
}

// go: internal/handlers/chat/rate_limit_bypass_combo_test.go::TestGetBestConnection_IgnoreRateLimitLiftsModelLock
#[test]
fn get_best_connection_ignore_rate_limit_lifts_model_lock() {
    let f = fixture();
    let lock_until = iso_in(ChronoDuration::hours(3));
    f.deepseek(
        "conn-flagged",
        1,
        &flagged_data(None, true, Some(&lock_until)),
    );
    f.deepseek(
        "conn-plain",
        2,
        &flagged_data(None, false, Some(&lock_until)),
    );

    assert_eq!(selected_id(&f), "conn-flagged");
    let conn: ProviderConnection = f
        .repo
        .get_provider_connection_by_id("conn-plain")
        .expect("read connection")
        .expect("connection");
    assert!(connection_model_blocked(&conn, "deepseek", "deepseek-chat"));
}

// go: internal/handlers/chat/rate_limit_bypass_combo_test.go::TestIsProviderAvailable_IgnoreRateLimitCountsAsAvailable
#[test]
fn provider_availability_counts_flagged_locked_connection() {
    let f = fixture();
    let lock_until = iso_in(ChronoDuration::hours(3));
    f.deepseek(
        "conn-flagged",
        1,
        &flagged_data(None, true, Some(&lock_until)),
    );
    f.deepseek(
        "conn-plain",
        2,
        &flagged_data(None, false, Some(&lock_until)),
    );

    assert!(
        f.repo
            .is_provider_available("deepseek", "deepseek-chat", None)
            .expect("availability")
    );
}

// go: internal/handlers/chat/rate_limit_bypass_combo_test.go::TestComboLockRetryable_FlaggedStaysSelectableNextRequest
#[tokio::test]
async fn flagged_connection_stays_selectable_after_retryable_429() {
    let upstream =
        spawn_mock(|_, _| Reply::json(429, r#"{"error":{"message":"rate limited"}}"#)).await;
    let f = fixture();
    f.insert_conn(
        "deepseek",
        "conn-flagged",
        1,
        &flagged_data(Some(&upstream.url), true, None),
    );
    f.combo(
        "flagged-stays-selectable",
        &["deepseek/deepseek-chat", "deepseek/deepseek-reasoner"],
        "fallback",
    );
    call(
        &f.app(),
        "/chat/completions",
        &chat("flagged-stays-selectable"),
    )
    .await;

    assert_eq!(selected_id(&f), "conn-flagged");
    let data: Value =
        serde_json::from_str(&f.connection_data("conn-flagged")).expect("connection data");
    assert!(data.get("rateLimitedUntil").is_none_or(Value::is_null));
}
