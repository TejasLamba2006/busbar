//! Go `IsAntigravityModelBlocked`: a 429 refreshes live quota, and the account the cache says is
//! spent is skipped by the next pick, for every model of the exhausted family.

mod common;

use axum::http::StatusCode;
use common::{Fixture, Reply, call, chat, fixture, iso_in, spawn_mock};
use busbar_chat::lanes::antigravity;
use serde_json::json;

fn seed(f: &Fixture, id: &str, priority: i64, base_url: &str) {
    f.insert_conn(
        "antigravity",
        id,
        priority,
        &json!({
            "accessToken": "test-access-token",
            "baseUrl": base_url,
            "allowPrivateNetworking": true,
            "projectId": "test-project",
            "providerSpecificData": {"projectId": "test-project"}
        })
        .to_string(),
    );
}

/// The quota cache is process-wide: tests that read or clear it take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const OK: &str = r#"{"response":{"candidates":[{"content":{"parts":[{"text":"hi"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}}}"#;

#[tokio::test]
async fn a_429_with_exhausted_family_quota_sends_the_next_request_to_another_account() {
    let _serial = SERIAL.lock().await;
    antigravity::clear_quota_cache();
    let spent = spawn_mock(|_, _| {
        Reply::json(
            429,
            r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"QUOTA_EXHAUSTED: Individual quota reached."}}"#,
        )
    })
    .await;
    let healthy = spawn_mock(|_, _| Reply::json(200, OK)).await;
    let reset = iso_in(chrono::Duration::hours(3));
    // First call: fetchAvailableModels lists no per-model quota (free tier); second call: the
    // weekly summary says the Gemini family is spent until `reset`.
    let weekly = json!({"groups":[{"displayName":"Gemini","buckets":[
        {"bucketId":"gemini_weekly","displayName":"Weekly","window":"weekly","remainingFraction":0,"resetTime":reset}
    ]}]})
    .to_string();
    let quota = spawn_mock(move |n, _| {
        if n == 1 {
            Reply::json(200, r#"{"models":{}}"#)
        } else {
            Reply::json(200, &weekly)
        }
    })
    .await;
    antigravity::set_quota_base_url(&quota.url);

    let f = fixture();
    seed(&f, "ag-spent", 1, &spent.url);
    seed(&f, "ag-healthy", 2, &healthy.url);

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("antigravity/gemini-3.8-flash-high")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(spent.hits() >= 1);
    assert_eq!(quota.hits(), 2, "live quota and the weekly summary were read");
    assert!(antigravity::is_model_blocked("ag-spent", "gemini-3.8-flash-low"), "family bucket blocks siblings");
    assert!(!antigravity::is_model_blocked("ag-healthy", "gemini-3.8-flash-low"));

    // A different model of the same family: the per-model lock cannot explain skipping the
    // account, only the quota cache can.
    let before = spent.hits();
    let served = healthy.hits();
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("antigravity/gemini-3.8-flash-low")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(spent.hits(), before, "the spent account is not dialled again");
    assert_eq!(healthy.hits(), served + 1);
    antigravity::clear_quota_cache();
}

#[tokio::test]
async fn a_404_alone_blocks_nothing_and_a_stale_reset_blocks_nothing() {
    let _serial = SERIAL.lock().await;
    antigravity::clear_quota_cache();
    let gone = spawn_mock(|_, _| Reply::json(404, r#"{"error":{"code":404,"message":"model not found"}}"#)).await;
    let other = spawn_mock(|_, _| Reply::json(200, OK)).await;
    let f = fixture();
    seed(&f, "ag-gone", 1, &gone.url);
    seed(&f, "ag-other", 2, &other.url);

    // A 404 is the model's answer, not a reason to rotate accounts.
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("antigravity/gemini-3.8-flash-high")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // The roster is advisory: the pair is only blocked once a roster is known and omits it.
    assert!(!antigravity::is_model_blocked("ag-gone", "gemini-3.8-flash-high"));
    antigravity::block_model_until("ag-gone", "gemini-3.8-flash-low", chrono::Utc::now() - chrono::Duration::minutes(1));
    assert!(!antigravity::is_model_blocked("ag-gone", "gemini-3.8-flash-low"), "a reset in the past blocks nothing");
    antigravity::block_model_until("ag-gone", "gemini-3.8-flash-low", chrono::Utc::now() + chrono::Duration::minutes(5));
    assert!(antigravity::is_model_blocked("ag-gone", "gemini-3.8-flash-low"));
    assert!(!antigravity::is_model_blocked("ag-gone", "gemini-3.8-flash-high"), "other models are untouched");
    antigravity::clear_quota_cache();
}

#[test]
fn weekly_summary_folds_groups_into_family_buckets() {
    let reset = "2030-01-01T00:00:00Z";
    let quotas = antigravity::parse_weekly_summary(
        json!({"groups":[
            {"displayName":"Gemini 4 Argon","buckets":[
                {"bucketId":"w","displayName":"Weekly","window":"weekly","remainingFraction":0.25,"resetTime":reset},
                {"bucketId":"s","displayName":"5h","window":"5h","disabled":true,"resetTime":reset}]},
            {"displayName":"Claude & GPT","buckets":[
                {"bucketId":"w","displayName":"Weekly","window":"weekly","remainingFraction":null}]}
        ]})
        .to_string()
        .as_bytes(),
    );
    assert_eq!(quotas["gemini_argon_weekly"].remaining_percentage, 25.0);
    assert_eq!(quotas["argon_weekly"], quotas["gemini_argon_weekly"]);
    assert_eq!(quotas["gemini_argon_session"].remaining_percentage, 0.0, "a disabled session bucket reads spent");
    assert!(!quotas.contains_key("claude_gpt_weekly"), "an unknown fraction stays unknown");
}

// go: internal/handlers/chat/antigravity_roster_advisory_test.go::TestAntigravityRosterMiss_IsAdvisory
#[tokio::test]
async fn a_model_missing_from_the_roster_is_still_attempted() {
    let _serial = SERIAL.lock().await;
    antigravity::clear_quota_cache();
    antigravity::set_roster("ag-test-advisory", &["gemini-3.8-flash-tiered"]);
    assert!(!antigravity::is_model_blocked("ag-test-advisory", "gemini-4-carbon"));
    assert!(!antigravity::is_model_blocked("ag-test-advisory", "gemini-4-argon"));
    // Only a real 404 parks the pair, and only that pair.
    antigravity::note_model_not_found("ag-test-advisory", "gemini-4-carbon");
    assert!(antigravity::is_model_blocked("ag-test-advisory", "gemini-4-carbon"));
    assert!(!antigravity::is_model_blocked("ag-test-advisory", "gemini-4-argon"));
    assert!(!antigravity::is_model_blocked("ag-test-advisory", "gemini-3.8-flash-tiered"));
    antigravity::clear_quota_cache();
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityQuota_StaleLockLifts
#[tokio::test]
async fn a_quota_lock_only_holds_until_its_reset() {
    let _serial = SERIAL.lock().await;
    antigravity::clear_quota_cache();
    let model = "gemini-3.8-flash-x";
    antigravity::block_model_until("ag-stale", model, chrono::Utc::now() - chrono::Duration::minutes(1));
    assert!(!antigravity::is_model_blocked("ag-stale", model), "the lock never lifts");
    antigravity::block_model_until("ag-stale", model, chrono::Utc::now() + chrono::Duration::hours(1));
    assert!(antigravity::is_model_blocked("ag-stale", model), "the quota lock is not enforced at all");
    antigravity::clear_quota_cache();
}
