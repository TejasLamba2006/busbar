//! Go `antigravity_quota_test.go`, `antigravity_roster_advisory_test.go` and the strike
//! re-assert test of `chat_v065_test.go`.

use chrono::{DateTime, Duration, Utc};
use busbar_chat::lanes::antigravity::{self as ag, ModelQuota, QuotaError};
use serde_json::json;

use crate::common::Reply;
use crate::util::spawn_by_path;

/// The quota cache and the quota base URL are process-wide: tests take turns.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Clean {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    base: String,
}

impl Drop for Clean {
    fn drop(&mut self) {
        ag::set_quota_base_url(&self.base);
        ag::clear_quota_cache();
    }
}

async fn turn() -> Clean {
    let guard = GATE.lock().await;
    let base = ag::quota_base_url();
    ag::clear_quota_cache();
    Clean { _guard: guard, base }
}

fn at(offset: Duration) -> DateTime<Utc> {
    Utc::now() + offset
}

fn quota(remaining: f64, reset: Option<DateTime<Utc>>) -> ModelQuota {
    ModelQuota { remaining_percentage: remaining, reset_at: reset }
}

fn models_reply(model: &str, fraction: f64, reset: Option<&str>) -> Reply {
    let mut info = json!({"remainingFraction": fraction});
    if let Some(reset) = reset {
        info["resetTime"] = json!(reset);
    }
    Reply::json(200, &json!({"models": {model: {"isInternal": false, "quotaInfo": info}}}).to_string())
}

const FETCH: &str = "/v1internal:fetchAvailableModels";
const SUMMARY: &str = "/v1internal:retrieveUserQuotaSummary";

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityQuota_RefreshAndBlock
#[tokio::test]
async fn a_refresh_blocks_the_exhausted_model_and_a_429_reports_its_reset() {
    let _turn = turn().await;
    let reset = (Utc::now() + Duration::minutes(30)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let reset_for_mock = reset.clone();
    let mock = spawn_by_path(move |_, headers| {
        if headers.get("authorization").map(String::as_str) != Some("Bearer test-ag-token") {
            return Reply::json(401, "unauthorized");
        }
        Reply::json(200, &json!({"models": {
            "gemini-3.7-flash-high": {"isInternal": false, "quotaInfo": {"remainingFraction": 0.0, "resetTime": reset_for_mock}},
            "gemini-3.5-flash-low": {"isInternal": false, "quotaInfo": {"remainingFraction": 0.85, "resetTime": reset_for_mock}},
        }}).to_string())
    })
    .await;
    ag::set_quota_base_url(&mock.url);
    let client = reqwest::Client::new();
    let conn = "test-ag-conn-1";

    let quotas = ag::refresh_quota(&client, conn, "test-ag-token", "test-project").await.expect("refresh");
    assert_eq!(quotas.len(), 2);
    assert!(ag::is_model_blocked(conn, "gemini-3.7-flash-high"), "the exhausted model is blocked");
    assert!(!ag::is_model_blocked(conn, "gemini-3.5-flash-low"), "the model with quota left is not");

    let reset_at = ag::handle_quota_error(
        &client,
        QuotaError {
            connection_id: conn,
            status: 429,
            model: "gemini-3.7-flash-high",
            access_token: "test-ag-token",
            project_id: "test-project",
            error_message: "",
        },
    )
    .await
    .expect("a future resetAt from the 429 handler");
    assert!(reset_at > Utc::now());
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityQuota_CoalescingAndThrottle
#[tokio::test]
async fn concurrent_refreshes_coalesce_and_the_next_one_is_throttled() {
    let _turn = turn().await;
    let mock = spawn_by_path(|_, _| models_reply("gemini-3.7-flash-high", 1.0, None).after(std::time::Duration::from_millis(50))).await;
    ag::set_quota_base_url(&mock.url);
    let client = reqwest::Client::new();
    let calls: Vec<_> = (0..5)
        .map(|_| {
            let client = client.clone();
            tokio::spawn(async move { ag::refresh_quota(&client, "test-ag-conn-throttle", "tok", "proj").await })
        })
        .collect();
    for call in calls {
        call.await.expect("join");
    }
    assert_eq!(mock.hits(), 1, "in-flight coalescing");
    ag::refresh_quota(&client, "test-ag-conn-throttle", "tok", "proj").await;
    assert_eq!(mock.hits(), 1, "the 30s throttle keeps the next refresh off the upstream");
}

const SUMMARY_FIXTURE: &str = r#"{"groups":[
    {"displayName":"Gemini Models","buckets":[{"bucketId":"gemini-weekly-bucket","displayName":"Gemini Weekly Limit","disabled":false,"remainingFraction":0.75,"resetTime":"2026-09-17T00:00:00Z"}]},
    {"displayName":"Claude & GPT Models","buckets":[{"bucketId":"claude-gpt-weekly-bucket","displayName":"Claude GPT Weekly","disabled":false,"remainingFraction":0.20,"resetTime":"2026-09-17T00:00:00Z"}]}
]}"#;

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityWeeklyQuota_ParseAndFetch
#[tokio::test]
async fn weekly_summary_parses_into_family_buckets_and_is_fetched_for_free_accounts() {
    let _turn = turn().await;
    let parsed = ag::parse_weekly_summary(SUMMARY_FIXTURE.as_bytes());
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed["gemini_weekly"].remaining_percentage, 75.0);
    assert_eq!(parsed["claude_gpt_weekly"].remaining_percentage, 20.0);

    let mock = spawn_by_path(|path, headers| {
        if headers.get("authorization").map(String::as_str) != Some("Bearer test-weekly-token") {
            return Reply::json(401, "{}");
        }
        if path == SUMMARY {
            Reply::json(200, SUMMARY_FIXTURE)
        } else {
            Reply::json(200, r#"{"models":{}}"#)
        }
    })
    .await;
    ag::set_quota_base_url(&mock.url);
    let fetched = ag::refresh_quota(&reqwest::Client::new(), "conn-weekly-fetch", "test-weekly-token", "proj-1")
        .await
        .expect("quota");
    assert_eq!(fetched.len(), 2, "expected 2 quotas from the weekly fetch");
    assert_eq!(mock.hits_on(SUMMARY), 1);
    assert_eq!(mock.hits_on(FETCH), 1);
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityWeeklyQuota_SessionBuckets
#[tokio::test]
async fn session_buckets_parse_apart_from_weekly_and_session_exhaustion_blocks() {
    let _turn = turn().await;
    let raw = r#"{"groups":[{"displayName":"Gemini Models","buckets":[
        {"bucketId":"gemini-weekly-bucket","displayName":"Gemini Weekly Limit","disabled":false,"remainingFraction":0.75,"resetTime":"2099-01-01T00:00:00Z"},
        {"bucketId":"gemini-5h-bucket","displayName":"Gemini Five Hour Limit","window":"5h","disabled":false,"remainingFraction":0.40,"resetTime":"2099-01-01T05:00:00Z"},
        {"bucketId":"gemini-5h-disabled","displayName":"Gemini 5h Limit","disabled":true,"remainingFraction":0.90,"resetTime":"2099-01-01T05:00:00Z"}]}]}"#;
    let parsed = ag::parse_weekly_summary(raw.as_bytes());
    assert_eq!(parsed.len(), 2, "expected weekly+session quotas, got {parsed:?}");
    assert_eq!(parsed["gemini_weekly"].remaining_percentage, 75.0);
    // First session bucket wins; the disabled duplicate must not overwrite it.
    assert_eq!(parsed["gemini_session"].remaining_percentage, 40.0);

    // A lone disabled session bucket pins to 0.
    let disabled_only = r#"{"groups":[{"displayName":"Gemini Models","buckets":[{"bucketId":"gemini-5h-x","displayName":"Gemini 5h","disabled":true,"remainingFraction":0.9}]}]}"#;
    assert_eq!(ag::parse_weekly_summary(disabled_only.as_bytes())["gemini_session"].remaining_percentage, 0.0);

    // Session exhaustion blocks family routing even with healthy weekly/model quota.
    let future = Some(at(Duration::hours(2)));
    ag::set_quotas(
        "test-conn-session-block",
        &[
            ("gemini-3.8-flash-x", quota(90.0, future)),
            ("gemini_weekly", quota(75.0, future)),
            ("gemini_session", quota(0.0, future)),
        ],
    );
    assert!(ag::is_model_blocked("test-conn-session-block", "gemini-3.8-flash-x"));
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityQuota_Generic429NoStrike
#[tokio::test]
async fn generic_429s_never_strike_but_explicit_quota_429s_block_on_the_third() {
    let _turn = turn().await;
    let model = "test-strike-model";
    let mock = spawn_by_path(move |_, _| models_reply(model, 0.9, Some("2099-01-01T00:00:00Z"))).await;
    ag::set_quota_base_url(&mock.url);
    let client = reqwest::Client::new();
    let error = |conn: &'static str, message: &'static str| {
        let client = client.clone();
        async move {
            ag::handle_quota_error(
                &client,
                QuotaError {
                    connection_id: conn,
                    status: 429,
                    model,
                    access_token: "token",
                    project_id: "proj",
                    error_message: message,
                },
            )
            .await
        }
    };

    let generic = r#"{"error":{"code":429,"message":"Request blocked for content reasons.","status":"RESOURCE_EXHAUSTED"}}"#;
    for i in 1..=5 {
        assert_eq!(error("test-conn-generic-429", generic).await, None, "generic 429 #{i} must not block");
    }
    assert!(!ag::is_model_blocked("test-conn-generic-429", model));

    let explicit = r#"{"error":{"code":429,"message":"Individual quota reached. Please upgrade your subscription.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"QUOTA_EXHAUSTED"}]}}"#;
    for i in 1..=2 {
        assert_eq!(error("test-conn-quota-429", explicit).await, None, "explicit quota 429 #{i} must not block yet");
    }
    assert!(error("test-conn-quota-429", explicit).await.is_some(), "explicit quota 429 #3 must trigger the strike block");
    assert!(ag::is_model_blocked("test-conn-quota-429", model), "blocked after 3 explicit quota 429s");
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestParseWeeklyQuotaSummary_Argon
#[test]
fn argon_buckets_fold_into_their_own_family() {
    let raw = r#"{"groups":[
        {"displayName":"Gemini 4 Argon","buckets":[{"bucketId":"gemini-argon-wtu-weekly","displayName":"Gemini 4 Argon Weekly Limit","remainingFraction":0.98,"resetTime":"2026-10-23T09:42:31Z","window":"weekly"}]},
        {"displayName":"Gemini Models","buckets":[{"bucketId":"gemini-weekly","displayName":"Gemini Weekly Limit","remainingFraction":0.75,"resetTime":"2026-10-23T09:42:31Z","window":"weekly"}]}]}"#;
    let parsed = ag::parse_weekly_summary(raw.as_bytes());
    assert_eq!(parsed["argon_weekly"].remaining_percentage, 98.0);
    assert_eq!(parsed["gemini_argon_weekly"].remaining_percentage, 98.0);
    assert_eq!(parsed["gemini_weekly"].remaining_percentage, 75.0);
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityQuota_ArgonIsolation
#[tokio::test]
async fn an_exhausted_argon_bucket_blocks_argon_models_only() {
    let _turn = turn().await;
    let future = Some(at(Duration::hours(1)));
    ag::set_quotas(
        "test-conn-argon-iso",
        &[("argon_weekly", quota(0.0, future)), ("gemini_weekly", quota(100.0, future))],
    );
    assert!(ag::is_model_blocked("test-conn-argon-iso", "gemini-4-argon"));
    assert!(ag::is_model_blocked("test-conn-argon-iso", "gemini-4-argon-high"));
    assert!(!ag::is_model_blocked("test-conn-argon-iso", "gemini-3.8-flash-high"));
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityQuota_ArgonUltraPlanFallback
#[tokio::test]
async fn argon_falls_back_to_the_gemini_bucket_when_it_has_none_of_its_own() {
    let _turn = turn().await;
    ag::set_quotas(
        "test-conn-argon-ultra",
        &[("gemini_weekly", quota(0.0, Some(at(Duration::hours(1)))))],
    );
    assert!(ag::is_model_blocked("test-conn-argon-ultra", "gemini-4-argon"));
    assert!(ag::is_model_blocked("test-conn-argon-ultra", "gemini-4-argon-high"));
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityQuota_Claude55AndCarbonAliases
#[tokio::test]
async fn a_base_model_is_blocked_by_its_exhausted_tier_variant() {
    let _turn = turn().await;
    let future = Some(at(Duration::hours(1)));
    ag::set_quotas(
        "test-conn-aliases",
        &[("claude-sonnet-5-5-high", quota(0.0, future)), ("gemini-4-carbon-high", quota(0.0, future))],
    );
    assert!(ag::is_model_blocked("test-conn-aliases", "claude-sonnet-5-5"));
    assert!(ag::is_model_blocked("test-conn-aliases", "gemini-4-carbon"));
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestParseWeeklyQuotaSummary_PointerDecode
#[test]
fn weekly_summary_omits_disabled_null_and_missing_fractions_and_keeps_windows_apart() {
    let raw = r#"{"groups":[
        {"displayName":"Claude & GPT Models","buckets":[
            {"bucketId":"claude-weekly-1","displayName":"Claude & GPT Weekly Limit","window":"weekly","disabled":false,"remainingFraction":0.85,"resetTime":"2026-10-25T00:00:00Z"},
            {"bucketId":"claude-session-1","displayName":"Claude & GPT 5h Limit","window":"5h","disabled":true,"remainingFraction":0.0,"resetTime":"2026-10-19T18:00:00Z"}]},
        {"displayName":"Gemini Models","buckets":[
            {"bucketId":"gemini-weekly-disabled","displayName":"Gemini Weekly Limit","window":"weekly","disabled":true,"remainingFraction":0.50},
            {"bucketId":"gemini-weekly-null","displayName":"Gemini Weekly Limit","window":"weekly","disabled":false,"remainingFraction":null},
            {"bucketId":"gemini-weekly-missing","displayName":"Gemini Weekly Limit","window":"weekly","disabled":false}]}]}"#;
    let parsed = ag::parse_weekly_summary(raw.as_bytes());
    assert_eq!(parsed["claude_gpt_weekly"].remaining_percentage, 85.0);
    assert_eq!(parsed["claude_gpt_session"].remaining_percentage, 0.0, "a disabled session reads spent");
    assert!(!parsed.contains_key("gemini_weekly"), "disabled/null/missing buckets are omitted");

    let weekly = |bucket: &str| {
        format!(r#"{{"groups":[{{"displayName":"Gemini Models","buckets":[{bucket}]}}]}}"#)
    };
    for bucket in [
        r#"{"bucketId":"g-w","window":"weekly","disabled":true,"remainingFraction":0.9}"#,
        r#"{"bucketId":"g-w","window":"weekly","disabled":false,"remainingFraction":null}"#,
        r#"{"bucketId":"g-w","window":"weekly","disabled":false}"#,
    ] {
        assert!(!ag::parse_weekly_summary(weekly(bucket).as_bytes()).contains_key("gemini_weekly"), "{bucket}");
    }
    let nested = r#"{"quotaSummary":{"groups":[{"displayName":"Gemini Models","buckets":[{"bucketId":"g-w","window":"weekly","disabled":false,"remainingFraction":0.42}]}]}}"#;
    assert_eq!(ag::parse_weekly_summary(nested.as_bytes())["gemini_weekly"].remaining_percentage, 42.0);
}

// go: internal/handlers/chat/antigravity_quota_test.go::TestAntigravityRoster_DropsUnservedModel
#[tokio::test]
async fn the_roster_is_advisory_and_only_a_404_parks_an_unserved_model() {
    let _turn = turn().await;
    let mock = spawn_by_path(|_, _| models_reply("gemini-3.8-flash-high", 1.0, None)).await;
    ag::set_quota_base_url(&mock.url);
    let conn = "conn-roster-test";
    ag::refresh_quota(&reqwest::Client::new(), conn, "tok", "proj").await.expect("refresh");
    assert!(!ag::is_model_blocked(conn, "claude-opus-5-5"), "a roster miss alone must not block routing");
    ag::note_model_not_found(conn, "gemini-3.8-flash-high");
    assert!(!ag::is_model_blocked(conn, "gemini-3.8-flash-high"), "a served model is never blocked by a 404 park");
    ag::note_model_not_found(conn, "claude-opus-5-5");
    assert!(ag::is_model_blocked(conn, "claude-opus-5-5"), "a model the upstream 404'd must be blocked");
}

// go: internal/handlers/chat/antigravity_roster_advisory_test.go::TestAntigravityModelNotFound_ParksThePair
#[tokio::test]
async fn a_404_parks_that_model_only() {
    let _turn = turn().await;
    let conn = "ag-test-404";
    ag::set_roster(conn, &["gemini-3.8-flash-tiered"]);
    ag::note_model_not_found(conn, "gemini-4-hydro");
    assert!(ag::is_model_blocked(conn, "gemini-4-hydro"), "a model the upstream 404'd must be parked");
    assert!(!ag::is_model_blocked(conn, "gemini-4-carbon"), "the park is per model, not per connection");
    assert!(!ag::is_model_blocked(conn, "gemini-3.8-flash-tiered"), "a roster member is unaffected");
}

// go: internal/handlers/chat/chat_v065_test.go::TestAntigravityQuota_StrikeReassert
#[tokio::test]
async fn three_explicit_strikes_block_and_a_later_optimistic_refresh_keeps_the_block() {
    let _turn = turn().await;
    let (conn, model) = ("test-conn-strike", "gemini-3.8-flash-high");
    let mock = spawn_by_path(move |_, _| models_reply(model, 0.9, Some("2099-01-01T00:00:00Z"))).await;
    ag::set_quota_base_url(&mock.url);
    let client = reqwest::Client::new();
    for i in 0..3 {
        let res = ag::handle_quota_error(
            &client,
            QuotaError {
                connection_id: conn,
                status: 429,
                model,
                access_token: "token",
                project_id: "proj",
                // The real marker is RATE_LIMIT_EXCEEDED (upstream's tests typo it).
                error_message: "RATE_LIMIT_EXCEEDED",
            },
        )
        .await;
        assert_eq!(res.is_some(), i == 2, "strike {}", i + 1);
    }
    assert!(ag::is_model_blocked(conn, model), "should be blocked after 3 strikes");
    // The refresh must re-assert the block even though upstream says 90%.
    ag::refresh_quota(&client, conn, "token", "proj").await.expect("refresh");
    assert!(ag::is_model_blocked(conn, model), "block should be re-asserted after an optimistic refresh");
    ag::clear_quota_cache();
    assert!(!ag::is_model_blocked(conn, model), "should not be blocked after clear");
}
