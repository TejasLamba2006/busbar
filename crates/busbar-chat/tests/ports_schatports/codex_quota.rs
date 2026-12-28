//! Go `codex_quota_test.go`: the process-local Codex quota cache and its wham/usage refresh.

use std::time::Duration;

use chrono::{DateTime, Utc};
use busbar_chat::codex_quota_block::*;
use busbar_chat::codexquota::Endpoints;
use busbar_chat::connections::{filter_codex_quota_exhausted, probe_codex_quota_unblocks};
use busbar_db::repo::ProviderConnection;
use serde_json::json;

use crate::common::{Reply, spawn_mock};

/// The cache, its throttle stamps and the refresh interval are process-wide: tests take turns.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Clean(#[allow(dead_code)] tokio::sync::MutexGuard<'static, ()>);

impl Drop for Clean {
    fn drop(&mut self) {
        clear_codex_quota_cache();
        set_min_codex_quota_refresh_interval(Duration::from_secs(30));
    }
}

async fn turn() -> Clean {
    let guard = GATE.lock().await;
    clear_codex_quota_cache();
    set_min_codex_quota_refresh_interval(Duration::from_secs(30));
    Clean(guard)
}

fn endpoints(url: &str) -> Endpoints {
    Endpoints {
        usage: url.into(),
        ..Endpoints::default()
    }
}

fn reset_body(reset: DateTime<Utc>) -> Vec<u8> {
    json!({"error": {"type": "usage_limit_reached", "resets_at": reset.timestamp()}})
        .to_string()
        .into_bytes()
}

fn exhausted_payload(reset: DateTime<Utc>) -> String {
    let at = reset.timestamp();
    format!(
        r#"{{"rate_limit":{{"primary_window":{{"used_percent":100,"reset_at":{at}}},"secondary_window":{{"used_percent":100,"reset_at":{at}}}}}}}"#
    )
}

fn in_one_hour() -> DateTime<Utc> {
    Utc::now() + chrono::Duration::hours(1)
}

fn whole_seconds(at: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp(at.timestamp(), 0).expect("timestamp")
}

/// Ages the throttle stamp so the next call actually refetches.
fn expire_throttle() {
    set_min_codex_quota_refresh_interval(Duration::ZERO);
}

async fn refresh(url: &str, id: &str) -> Result<CodexConnectionQuota, String> {
    refresh_codex_quota(&reqwest::Client::new(), &endpoints(url), id, "tok").await
}

fn session_reset(id: &str) -> Option<DateTime<Utc>> {
    cached_codex_quota(id).expect("cached reading").session.reset_at
}

fn weekly_reset(id: &str) -> Option<DateTime<Utc>> {
    cached_codex_quota(id).expect("cached reading").weekly.reset_at
}

// go: internal/handlers/chat/codex_quota_test.go::TestNoteCodexQuotaError_CachesUsageLimitReached
#[tokio::test]
async fn usage_limit_reached_429_blocks_the_account_until_its_reset() {
    let _turn = turn().await;
    let reset = whole_seconds(Utc::now() + chrono::Duration::minutes(90));
    assert!(!is_codex_connection_exhausted("conn-1"), "a fresh connection must not be exhausted");
    let got = note_codex_quota_error("conn-1", 429, &reset_body(reset));
    assert_eq!(got, Some(reset));
    assert!(is_codex_connection_exhausted("conn-1"));
}

// go: internal/handlers/chat/codex_quota_test.go::TestNoteCodexQuotaError_IgnoresNonQuota429
#[tokio::test]
async fn non_quota_429s_cache_nothing() {
    for (name, status, body) in [
        ("generic 429 without the marker", 429, r#"{"error":{"type":"rate_limit_error","message":"Too many requests"}}"#),
        ("429 with a past reset", 429, r#"{"error":{"type":"usage_limit_reached","resets_at":1000000000}}"#),
        ("429 with no reset at all", 429, r#"{"error":{"type":"usage_limit_reached","message":"slow down"}}"#),
        ("403 is not a quota signal", 403, r#"{"error":{"type":"usage_limit_reached","resets_at":4102444800}}"#),
        ("malformed body", 429, "not json"),
    ] {
        let _turn = turn().await;
        assert_eq!(note_codex_quota_error("conn-x", status, body.as_bytes()), None, "{name}");
        assert!(!is_codex_connection_exhausted("conn-x"), "{name}: must not block on a non-quota 429");
    }
}

// go: internal/handlers/chat/codex_quota_test.go::TestNoteCodexQuotaError_ResetsInSeconds
#[tokio::test]
async fn resets_in_seconds_is_relative_to_now() {
    let _turn = turn().await;
    let got = note_codex_quota_error(
        "conn-rel",
        429,
        br#"{"error":{"type":"usage_limit_reached","resets_in_seconds":3600}}"#,
    )
    .expect("a reset from resets_in_seconds");
    let delta = got - Utc::now();
    assert!(
        delta > chrono::Duration::minutes(55) && delta < chrono::Duration::minutes(65),
        "reset in {delta}, want roughly 1h"
    );
}

// go: internal/handlers/chat/codex_quota_test.go::TestIsCodexConnectionExhausted_WeeklyWindowBlocksToo
#[tokio::test]
async fn an_exhausted_weekly_window_blocks_even_with_a_healthy_session() {
    let _turn = turn().await;
    store_codex_quota(
        "conn-week",
        CodexConnectionQuota {
            session: CodexQuotaWindow {
                remaining_percentage: 80.0,
                reset_at: Some(Utc::now() + chrono::Duration::hours(1)),
            },
            has_session: true,
            weekly: CodexQuotaWindow {
                remaining_percentage: 0.0,
                reset_at: Some(Utc::now() + chrono::Duration::days(3)),
            },
            has_weekly: true,
            ..CodexConnectionQuota::default()
        },
    );
    assert!(is_codex_connection_exhausted("conn-week"));
}

// go: internal/handlers/chat/codex_quota_test.go::TestIsCodexConnectionExhausted_PastResetDoesNotBlock
#[tokio::test]
async fn a_past_or_unknown_reset_never_blocks() {
    let _turn = turn().await;
    store_codex_quota(
        "conn-old",
        CodexConnectionQuota {
            session: CodexQuotaWindow {
                remaining_percentage: 0.0,
                reset_at: Some(Utc::now() - chrono::Duration::minutes(1)),
            },
            has_session: true,
            ..CodexConnectionQuota::default()
        },
    );
    store_codex_quota(
        "conn-unknown-reset",
        CodexConnectionQuota {
            session: CodexQuotaWindow { remaining_percentage: 0.0, reset_at: None },
            has_session: true,
            ..CodexConnectionQuota::default()
        },
    );
    assert!(!is_codex_connection_exhausted("conn-old"), "an expired reset must not block");
    // Without a reset there is no bound on the skip, and an unbounded block is permanent.
    assert!(!is_codex_connection_exhausted("conn-unknown-reset"));
}

// go: internal/handlers/chat/codex_quota_test.go::TestRefreshCodexQuota_ReassertsBlockOnOptimisticRefresh
#[tokio::test]
async fn a_refresh_that_still_reports_the_limit_does_not_clear_a_live_block() {
    let _turn = turn().await;
    let mock = spawn_mock(|_, _| {
        Reply::json(200, r#"{"rate_limit":{"limit_reached":true,"primary_window":{"used_percent":10},"secondary_window":{"used_percent":20}}}"#)
    })
    .await;
    let reset = in_one_hour();
    block_codex_connection_until("conn-block", reset);
    refresh(&mock.url, "conn-block").await.expect("refresh");
    assert!(is_codex_connection_exhausted("conn-block"));
    assert_eq!(session_reset("conn-block"), Some(reset), "session reset is the 429's");
}

// go: internal/handlers/chat/codex_quota_test.go::TestRefreshCodexQuota_ReassertFollowsBlockedWidth
#[tokio::test]
async fn the_reasserted_block_follows_the_session_width_only() {
    let _turn = turn().await;
    let mock = spawn_mock(|_, _| {
        Reply::json(200, r#"{"rate_limit":{"primary_window":{"used_percent":10},"secondary_window":{"used_percent":20}}}"#)
    })
    .await;
    let reset = whole_seconds(in_one_hour());
    block_codex_connection_until("conn-weekly", reset);
    let mut parked = cached_codex_quota("conn-weekly").expect("parked");
    parked.weekly = CodexQuotaWindow {
        remaining_percentage: 0.0,
        reset_at: Some(reset + chrono::Duration::hours(48)),
    };
    parked.has_weekly = true;
    store_codex_quota("conn-weekly", parked);

    refresh(&mock.url, "conn-weekly").await.expect("refresh");
    assert!(is_codex_connection_exhausted("conn-weekly"), "an optimistic refresh keeps a parked account parked");
    assert_eq!(session_reset("conn-weekly"), Some(reset));
    // The weekly width was never the one proved closed, so it takes the reading.
    assert_eq!(weekly_reset("conn-weekly"), None);
}

// go: internal/handlers/chat/codex_quota_test.go::TestRefreshCodexQuota_CachesExhaustedWindow
#[tokio::test]
async fn an_exhausted_reading_is_cached_and_blocks() {
    let _turn = turn().await;
    let payload = exhausted_payload(whole_seconds(Utc::now() + chrono::Duration::hours(2)));
    let mock = spawn_mock(move |_, _| Reply::json(200, &payload)).await;
    let q = refresh(&mock.url, "conn-dead").await.expect("refresh");
    assert!(q.has_session && q.has_weekly, "expected both windows cached, got {q:?}");
    assert_eq!(q.session.remaining_percentage, 0.0);
    assert!(is_codex_connection_exhausted("conn-dead"));
}

// go: internal/handlers/chat/codex_quota_test.go::TestRefreshCodexQuota_ThrottlesRepeatCalls
#[tokio::test]
async fn repeat_refreshes_inside_the_window_hit_wham_once() {
    let _turn = turn().await;
    let mock = spawn_mock(|_, _| {
        Reply::json(200, r#"{"rate_limit":{"limit_reached":true,"primary_window":{"used_percent":5}}}"#)
    })
    .await;
    for _ in 0..5 {
        refresh(&mock.url, "conn-throttle").await.expect("refresh");
    }
    assert_eq!(mock.hits(), 1, "wham calls (30s throttle)");
}

// go: internal/handlers/chat/codex_quota_test.go::TestRefreshCodexQuota_FailOpenPreservesLastReading
#[tokio::test]
async fn a_failed_refresh_keeps_the_last_reading() {
    let _turn = turn().await;
    let payload = exhausted_payload(Utc::now() + chrono::Duration::hours(2));
    let healthy = spawn_mock(move |_, _| Reply::json(200, &payload)).await;
    refresh(&healthy.url, "conn-failopen").await.expect("refresh");
    assert!(is_codex_connection_exhausted("conn-failopen"), "blocked after a successful read");

    let failing = spawn_mock(|_, _| Reply::json(500, "{}")).await;
    expire_throttle();
    assert!(refresh(&failing.url, "conn-failopen").await.is_err(), "a failing wham endpoint errors");
    assert!(is_codex_connection_exhausted("conn-failopen"), "a failed refresh must not clear the block");
}

// go: internal/handlers/chat/codex_quota_test.go::TestRefreshCodexQuota_CoalescesConcurrentCalls
#[tokio::test]
async fn concurrent_refreshes_share_one_fetch() {
    let _turn = turn().await;
    let mock = spawn_mock(|_, _| {
        Reply::json(200, r#"{"rate_limit":{"primary_window":{"used_percent":5}}}"#)
            .after(Duration::from_millis(300))
    })
    .await;
    let url = mock.url.clone();
    let calls: Vec<_> = (0..6)
        .map(|_| {
            let url = url.clone();
            tokio::spawn(async move { refresh(&url, "conn-coalesce").await })
        })
        .collect();
    for call in calls {
        call.await.expect("join").expect("refresh");
    }
    assert_eq!(mock.hits(), 1, "wham calls (in-flight coalescing)");
}

// go: internal/handlers/chat/codex_quota_test.go::TestRefreshCodexQuota_RequiresInputs
#[tokio::test]
async fn refresh_needs_a_connection_id_and_a_token() {
    let _turn = turn().await;
    let client = reqwest::Client::new();
    let ep = Endpoints::default();
    assert!(refresh_codex_quota(&client, &ep, "", "tok").await.is_err());
    assert!(refresh_codex_quota(&client, &ep, "conn", "").await.is_err());
}

// go: internal/handlers/chat/codex_quota_test.go::TestClearCodexQuotaBlock_UnblocksOnSuccess
#[tokio::test]
async fn clearing_the_block_releases_the_account() {
    let _turn = turn().await;
    block_codex_connection_until("conn-ok", in_one_hour());
    assert!(is_codex_connection_exhausted("conn-ok"), "expected a block");
    clear_codex_quota_block("conn-ok");
    assert!(!is_codex_connection_exhausted("conn-ok"));
}

// go: internal/handlers/chat/codex_quota_test.go::TestCodexConnectionIsSkippedByQuotaCache
#[tokio::test]
async fn the_picker_skips_a_parked_codex_account_and_only_codex() {
    let _turn = turn().await;
    let f = crate::common::fixture();
    f.insert_conn("codex", "conn-1", 1, r#"{"apiKey":"a"}"#);
    f.insert_conn("codex", "conn-2", 2, r#"{"apiKey":"b"}"#);
    let pick = |provider: &str| {
        f.state
            .get_best_connection(provider, "", &[], "gpt-6-sol", &busbar_chat::connections::SelectCtx::default())
    };
    assert_eq!(pick("codex").expect("fresh").conn.id, "conn-1", "a fresh codex connection is not blocked");
    block_codex_connection_until("conn-1", in_one_hour());
    assert_eq!(pick("codex").expect("fallback").conn.id, "conn-2", "the pre-filter skips an exhausted account");
    // Provider isolation: the codex cache applies to codex rows only.
    f.insert_conn("antigravity", "conn-1-ag", 1, r#"{"apiKey":"c"}"#);
    block_codex_connection_until("conn-1-ag", in_one_hour());
    assert_eq!(pick("antigravity").expect("antigravity").conn.id, "conn-1-ag");
}

// go: internal/handlers/chat/codex_quota_test.go::TestRefreshCodexQuota_FreshUnlimitedSnapshotClearsBlock
#[tokio::test]
async fn only_an_explicit_limit_lifted_snapshot_releases_a_block() {
    for (name, body, want_exhausted) in [
        ("limit_reached false releases the block", r#"{"rate_limit":{"limit_reached":false,"primary_window":{"used_percent":10},"secondary_window":{"used_percent":20}}}"#, false),
        ("optimistic percentages alone do not release it", r#"{"rate_limit":{"primary_window":{"used_percent":10},"secondary_window":{"used_percent":20}}}"#, true),
        ("limit_reached true keeps it", r#"{"rate_limit":{"limit_reached":true,"primary_window":{"used_percent":10}}}"#, true),
    ] {
        let _turn = turn().await;
        let mock = spawn_mock(move |_, _| Reply::json(200, body)).await;
        block_codex_connection_until("conn-unblock", in_one_hour());
        // The block always follows an earlier read, so the throttle is warm.
        expire_throttle();
        refresh(&mock.url, "conn-unblock").await.expect("refresh");
        assert_eq!(is_codex_connection_exhausted("conn-unblock"), want_exhausted, "{name}");
    }
}

// go: internal/handlers/chat/codex_quota_test.go::TestRefreshCodexQuota_CachedSnapshotDoesNotClearBlock
#[tokio::test]
async fn a_throttled_cache_hit_never_clears_a_block() {
    let _turn = turn().await;
    let mock = spawn_mock(|_, _| {
        Reply::json(200, r#"{"rate_limit":{"limit_reached":false,"primary_window":{"used_percent":10}}}"#)
    })
    .await;
    refresh(&mock.url, "conn-cached").await.expect("refresh");
    // Park it after the healthy read, so the cached row carries limit_reached false.
    block_codex_connection_until("conn-cached", in_one_hour());
    assert!(is_codex_connection_exhausted("conn-cached"), "precondition: expected a block");
    refresh(&mock.url, "conn-cached").await.expect("refresh");
    assert!(is_codex_connection_exhausted("conn-cached"), "a throttled cache hit must not clear the block");
    assert_eq!(mock.hits(), 1, "the second call must be a cache hit");
}

fn codex_conn(id: &str, token: &str) -> ProviderConnection {
    serde_json::from_value(json!({
        "id": id, "provider": "codex", "authType": "apikey", "isActive": 1,
        "data": json!({"apiKey": token}).to_string(),
        "createdAt": "2026-07-18T00:00:00Z", "updatedAt": "2026-07-18T00:00:00Z"
    }))
    .expect("connection row")
}

// go: internal/handlers/chat/codex_quota_test.go::TestFilterCodexQuotaExhausted_ProbesAllParkedRows
#[tokio::test]
async fn an_all_parked_list_is_probed_and_only_an_out_of_band_reset_releases_it() {
    let exhausted = exhausted_payload(Utc::now() + chrono::Duration::hours(1));
    for (name, body, status, want_exhausted) in [
        ("out-of-band reset releases the account", r#"{"rate_limit":{"limit_reached":false,"primary_window":{"used_percent":5}}}"#.to_owned(), 200, false),
        ("still limited keeps the block", exhausted, 200, true),
        ("probe failure preserves the block", "{}".to_owned(), 500, true),
    ] {
        let _turn = turn().await;
        let mock = spawn_mock(move |_, _| Reply::json(status, &body)).await;
        let f = crate::common::fixture();
        let state = {
            let mut state = f.state.clone();
            state.codex_quota_endpoints = std::sync::Arc::new(endpoints(&mock.url));
            state
        };
        let conns = vec![codex_conn("conn-parked", "tok")];
        block_codex_connection_until("conn-parked", in_one_hour());
        // The all-parked fail-open keeps the input either way, so what the probe released shows
        // up in the block, not in the slice length.
        assert_eq!(filter_codex_quota_exhausted("codex", conns.clone()).len(), conns.len(), "{name}");
        probe_codex_quota_unblocks(&state, &conns).await;
        assert_eq!(mock.hits(), 1, "{name}: wham probes");
        assert_eq!(is_codex_connection_exhausted("conn-parked"), want_exhausted, "{name}");
    }
}

// go: internal/handlers/chat/codex_quota_test.go::TestFilterCodexQuotaExhausted_ProbeThrottled
#[tokio::test]
async fn the_probe_does_not_rehit_wham_inside_the_refresh_interval() {
    let _turn = turn().await;
    let payload = exhausted_payload(Utc::now() + chrono::Duration::hours(1));
    let mock = spawn_mock(move |_, _| Reply::json(200, &payload)).await;
    let f = crate::common::fixture();
    let mut state = f.state.clone();
    state.codex_quota_endpoints = std::sync::Arc::new(endpoints(&mock.url));
    let conns = vec![codex_conn("conn-throttled", "tok")];
    block_codex_connection_until("conn-throttled", in_one_hour());
    for _ in 0..3 {
        probe_codex_quota_unblocks(&state, &conns).await;
    }
    assert_eq!(mock.hits(), 1, "wham probes (30s throttle)");
}
