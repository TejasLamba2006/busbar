use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

const BODY: &str = r#"{
    "five_hour": {"utilization": 87, "resets_at": "2026-10-11T20:00:00Z"},
    "seven_day": {"utilization": 12.5, "resets_at": "2026-10-17T10:00:00Z"},
    "seven_day_opus": {"utilization": 40, "resets_at": "2026-10-17T10:00:00Z"},
    "seven_day_oauth_apps": null,
    "limits": [
        {"kind": "weekly_scoped", "percent": 33, "resets_at": "2026-10-17T10:00:00Z",
         "scope": {"model": {"display_name": "Fable"}}},
        {"kind": "session", "percent": 90}
    ]
}"#;

async fn claude_server(
    usage: impl Fn(&crate::usage::live::testutil::Seen) -> Reply + Send + Sync + 'static,
) -> (Mock, ClaudeUrls) {
    let mock = serve(move |seen| {
        if seen.path == "/api/oauth/profile" {
            Reply::json(r#"{"organization":{"organization_type":"claude_pro"}}"#)
        } else {
            usage(seen)
        }
    })
    .await;
    let urls = ClaudeUrls {
        usage: format!("{}/api/oauth/usage", mock.url),
        profile: format!("{}/api/oauth/profile", mock.url),
    };
    (mock, urls)
}

fn usage_calls(mock: &Mock) -> usize {
    mock.calls_to("/api/oauth/usage").len()
}

fn num(row: &Value, key: &str) -> f64 {
    row[key].as_f64().unwrap_or(f64::NAN)
}

// go: internal/handlers/dashboard/usage_claude_test.go::TestFetchClaudeUsage_RendersWindows
#[tokio::test]
async fn renders_windows() {
    let (mock, urls) = claude_server(|_| Reply::json(BODY)).await;
    let res = fetch_claude_usage(&client(), &urls, "tok-render").await;
    assert_eq!(res.message, "");
    assert_eq!(res.plan, "Claude Code");
    let seen = &mock.calls_to("/api/oauth/usage")[0];
    assert_eq!(seen.header("authorization"), "Bearer tok-render");
    assert_eq!(seen.header("anthropic-beta"), USAGE_BETA);
    assert!(seen.header("user-agent").starts_with("claude-cli/"));
    assert!(seen.query.contains("cedar_ember=1&skip_spend=1"));
    let want = [
        ("session (5h)", 87.0),
        ("weekly (7d)", 12.5),
        ("weekly opus (7d)", 40.0),
        ("weekly fable (7d)", 33.0),
    ];
    assert_eq!(res.quotas.len(), want.len(), "{:?}", res.quotas);
    for (name, used) in want {
        let row = &res.quotas[name];
        assert_eq!(num(row, "used"), used, "{name}");
        assert_eq!(num(row, "remaining"), 100.0 - used, "{name}");
        assert_eq!(num(row, "total"), 100.0, "{name}");
    }
    assert_eq!(
        res.quotas["session (5h)"]["resetAt"],
        "2026-10-11T20:00:00Z"
    );
    assert_eq!(res.extra["subscription"]["plan"], "Pro");
}

// go: internal/handlers/dashboard/usage_claude_test.go::TestFetchClaudeUsage_ClampsUtilization
#[tokio::test]
async fn clamps_utilization() {
    let (_mock, urls) = claude_server(|_| {
        Reply::json(r#"{"five_hour":{"utilization":140},"seven_day":{"utilization":-3}}"#)
    })
    .await;
    let res = fetch_claude_usage(&client(), &urls, "tok-clamp").await;
    assert_eq!(num(&res.quotas["session (5h)"], "remaining"), 0.0);
    assert_eq!(num(&res.quotas["weekly (7d)"], "used"), 0.0);
    assert!(res.quotas["session (5h)"]["resetAt"].is_null());
}

// go: internal/handlers/dashboard/usage_claude_test.go::TestFetchClaudeUsage_NoWindows
#[tokio::test]
async fn no_windows() {
    let (_mock, urls) =
        claude_server(|_| Reply::json(r#"{"five_hour":null,"seven_day":null}"#)).await;
    let res = fetch_claude_usage(&client(), &urls, "tok-empty").await;
    assert!(res.quotas.is_empty() && !res.message.is_empty());
}

// go: internal/handlers/dashboard/usage_claude_test.go::TestFetchClaudeUsage_RequiresToken
#[tokio::test]
async fn requires_token() {
    let res = fetch_claude_usage(&client(), &ClaudeUrls::default(), "  ").await;
    assert!(!res.message.is_empty() && res.quotas.is_empty());
}

// The reactive window read for a relay-bound connection is addressed to the relay and names the
// real usage endpoint (Go `usageDoWithClient` over the connection's own client).
#[tokio::test]
async fn reactive_read_on_a_relay_pool_leaves_through_the_relay() {
    let relay = serve(|_| Reply::json(r#"{"five_hour":{"utilization":25,"resets_at":"2026-09-28T17:00:00Z"}}"#)).await;
    let egress = busbar_chat::egress_client::EgressClient::new(client(), Some(relay.url.clone()));
    let (remaining, reset_at) =
        fetch_reactive_usage(&egress, "https://claude-usage.invalid/api/oauth/usage", "tok")
            .await
            .expect("reactive read");
    assert_eq!(remaining, 75.0);
    assert!(!reset_at.is_empty());
    let call = &relay.calls()[0];
    assert_eq!(call.header("x-relay-target"), "https://claude-usage.invalid");
    assert_eq!(call.header("x-relay-path"), "/api/oauth/usage?cedar_ember=1&skip_spend=1");
    assert_eq!(call.header("authorization"), "Bearer tok");
}

// go: internal/handlers/dashboard/usage_claude_test.go::TestFetchClaudeUsage_UnauthorizedTriggersRefreshPath
#[tokio::test]
async fn unauthorized_triggers_refresh_path() {
    let (_mock, urls) = claude_server(|_| Reply::status(401)).await;
    let res = fetch_claude_usage(&client(), &urls, "tok-401").await;
    assert!(
        crate::usage::credentials::is_auth_expired_message(&res.message),
        "{}",
        res.message
    );
}

// go: internal/handlers/dashboard/usage_claude_test.go::TestFetchClaudeUsage_CachesSuccessfulReads
#[tokio::test]
async fn caches_successful_reads() {
    let (mock, urls) = claude_server(|_| Reply::json(BODY)).await;
    for _ in 0..3 {
        fetch_claude_usage(&client(), &urls, "tok-cache").await;
    }
    assert_eq!(usage_calls(&mock), 1);
}

// go: internal/handlers/dashboard/usage_claude_test.go::TestFetchClaudeUsage_429CoolsDownAndServesStale
#[tokio::test]
async fn rate_limit_cools_down_and_serves_stale() {
    let limited = Arc::new(AtomicBool::new(false));
    let flag = limited.clone();
    let (mock, urls) = claude_server(move |_| {
        if flag.load(Ordering::SeqCst) {
            Reply::status(429).header("Retry-After", "30")
        } else {
            Reply::json(BODY)
        }
    })
    .await;
    fetch_claude_usage(&client(), &urls, "tok-429").await;
    // Age the cached reading out, then rate-limit upstream.
    update(&usage_key("tok-429"), |e| {
        e.expires_at = Some(Instant::now() - Duration::from_secs(1))
    });
    limited.store(true, Ordering::SeqCst);
    let res = fetch_claude_usage(&client(), &urls, "tok-429").await;
    assert!(
        res.quotas.contains_key("session (5h)"),
        "a 429 must keep the last good reading"
    );
    let before = usage_calls(&mock);
    fetch_claude_usage(&client(), &urls, "tok-429").await;
    assert_eq!(
        usage_calls(&mock),
        before,
        "token asked again during cooldown"
    );
}

// go: internal/handlers/dashboard/usage_claude_test.go::TestFetchClaudeUsage_429WithoutHistoryIsBareMessage
#[tokio::test]
async fn rate_limit_without_history_is_bare_message() {
    let (_mock, urls) = claude_server(|_| Reply::status(429)).await;
    let res = fetch_claude_usage(&client(), &urls, "tok-429-cold").await;
    assert!(!res.message.is_empty() && res.quotas.is_empty() && res.bare);
}

// go: internal/handlers/dashboard/usage_claude_test.go::TestFetchProviderUsage_DispatchesClaude
#[tokio::test]
async fn dispatches_claude() {
    let (_mock, urls) = claude_server(|_| Reply::json(BODY)).await;
    let endpoints = crate::usage::live::Endpoints {
        claude: urls,
        ..Default::default()
    };
    let res = crate::usage::live::fetch_provider_usage(
        &client(),
        &endpoints,
        "claude",
        &json!({"accessToken": "tok-dispatch"}),
    )
    .await
    .expect("claude handled");
    assert!(res.quotas.contains_key("session (5h)"));
    assert!(!res.to_response()["quotas"].as_object().unwrap().is_empty());
}

// go: internal/handlers/dashboard/usage_claude_plan_test.go::TestClaudeProfilePlan
#[test]
fn profile_plan_cases() {
    let cases = [
        (
            r#"{"organization":{"organization_type":"claude_max","rate_limit_tier":"default_claude_max_20x"}}"#,
            "Max 20x",
        ),
        (
            r#"{"organization":{"organization_type":"claude_max","rate_limit_tier":"default_claude_max_5x"}}"#,
            "Max 5x",
        ),
        (
            r#"{"organization":{"organization_type":"claude_max"}}"#,
            "Max",
        ),
        (
            r#"{"organization":{"organization_type":"claude_pro"}}"#,
            "Pro",
        ),
        (
            r#"{"organization":{"organization_type":"claude_team"}}"#,
            "Team",
        ),
        (
            r#"{"organization":{"organization_type":"claude_desktop"}}"#,
            "",
        ),
        (r#"{"account":{"uuid":"x"}}"#, ""),
        ("not json", ""),
    ];
    for (body, want) in cases {
        assert_eq!(claude_profile_plan(body.as_bytes()), want, "{body}");
    }
}

// go: internal/handlers/dashboard/usage_claude_plan_test.go::TestClaudeProfilePlan_TierDoesNotLeakAcrossSeats
#[test]
fn profile_plan_tier_does_not_leak_across_seats() {
    let body = br#"{"organization":{"organization_type":"claude_pro","rate_limit_tier":"default_claude_max_20x"}}"#;
    assert_eq!(claude_profile_plan(body), "Pro");
}

#[test]
fn counts_only_usable_unpaused_reset_credits() {
    let res = parse_claude_usage(usage_json(
        br#"{"five_hour":{"utilization":1},"cedar_ember":{"grants":[
            {"resets_left":2},{"resets_left":3,"paused":true},{"resets_left":4,"usable_now":false},{"resets_left":0}]}}"#,
    ));
    assert_eq!(res.extra["resetCredits"]["availableCount"], 2);
}

#[test]
fn a_refused_reading_shows_the_windows_of_the_last_answers() {
    let refused = || super::UsageResult { message: "rate-limited".into(), bare: true, ..Default::default() };
    assert!(super::with_seen_windows("seen-none", refused()).quotas.is_empty());
    let reset = chrono::Utc::now().timestamp() + 3600;
    let mut headers = http::HeaderMap::new();
    headers.insert("anthropic-ratelimit-unified-7d-utilization", "0.91".parse().unwrap());
    headers.insert("anthropic-ratelimit-unified-7d-reset", reset.to_string().parse().unwrap());
    busbar_chat::claude_windows::note("seen-one", &headers);
    let shown = super::with_seen_windows("seen-one", refused()).to_response();
    assert_eq!(shown["quotas"]["weekly (7d)"]["remaining"], 9, "{shown}");
    assert_eq!(shown["message"], serde_json::Value::Null, "{shown}");
}
