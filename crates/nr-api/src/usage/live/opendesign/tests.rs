use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::usage::live::testutil::{Reply, client, serve};

fn od(url: &str) -> OpenDesign {
    OpenDesign::new(url)
}

fn data(key: &str) -> Value {
    json!({"providerSpecificData": {"controlKey": key}})
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestOpenDesignDecimal_ParsesBigIntSafe
#[test]
fn decimal_parses_big_int_safe() {
    let cases: [(Option<Value>, Option<&str>); 8] = [
        (None, None),
        (Some(json!("")), None),
        (Some(json!("42")), Some("42/1")),
        (Some(json!("3.5")), Some("7/2")),
        (
            Some(json!("99999999999999999999.5")),
            Some("199999999999999999999/2"),
        ),
        (Some(json!(2.25)), Some("9/4")),
        (Some(json!(1.25)), Some("5/4")),
        (Some(json!("not-a-number")), None),
    ];
    for (input, want) in cases {
        let got = decimal(input.as_ref()).map(Rat::render);
        assert_eq!(got.as_deref(), want, "input {input:?}");
    }
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestOpenDesignPercent_IsExactAcrossFloat64Boundary
#[test]
fn percent_is_exact_across_float64_boundary() {
    let used = decimal(Some(&json!("99999999999999999999.5"))).unwrap();
    let limit = decimal(Some(&json!("100000000000000000000.0"))).unwrap();
    let pct_f = used
        .mul(Rat::int(1000))
        .and_then(|r| r.div(limit))
        .and_then(|r| r.mul(Rat { n: 1, d: 10 }))
        .unwrap()
        .to_f64();
    assert_eq!(((pct_f * 10.0).round() / 10.0).max(0.0), 100.0);
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestOpenDesignWindowName_Boundaries
#[test]
fn window_name_boundaries() {
    let cases = [
        (None, "Allowance"),
        (Some(json!(0)), "Allowance"),
        (Some(json!(7 * 24 * 3600)), "7 days"),
        (Some(json!(14 * 24 * 3600)), "14 days"),
        (Some(json!(24 * 3600)), "1 days"),
        (Some(json!(3600)), "1 hours"),
        (Some(json!(1800)), "30 minutes"),
        (Some(json!(90)), "2 minutes"),
    ];
    for (input, want) in cases {
        assert_eq!(window_name(input.as_ref()), want);
    }
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestOpenDesignPlanLabel
#[test]
fn plan_labels() {
    for (tier, want) in [
        ("", "Open Design"),
        ("free", "Design Plan Free"),
        ("pro", "Design Plan Pro"),
        ("enterprise", "Design Plan Enterprise"),
    ] {
        assert_eq!(plan_label(tier), want);
    }
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestControlKeyOfPsd
#[test]
fn control_key_of_psd_cases() {
    let with = |key: &str| json!({"controlKey": key}).as_object().cloned().unwrap();
    assert_eq!(
        control_key_of_psd(Some(&with("vela_ctrl_live_abc")), "sk-other"),
        "vela_ctrl_live_abc"
    );
    assert_eq!(
        control_key_of_psd(Some(&with("")), "vela_ctrl_live_xyz"),
        "vela_ctrl_live_xyz"
    );
    assert_eq!(control_key_of_psd(None, "sk-runtime"), "");
    assert_eq!(
        control_key_of_psd(None, "vela_ctrl_live_xyz"),
        "vela_ctrl_live_xyz"
    );
    assert_eq!(control_key_of_psd(None, ""), "");
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestFetchOpenDesignUsage_RuntimeKeyReturnsMessage
#[tokio::test]
async fn runtime_key_returns_message() {
    let res = fetch_open_design_usage(
        &client(),
        &od("http://unused"),
        &json!({"apiKey": "sk-runtime-only"}),
    )
    .await;
    assert!(res.message.contains("sign-in"), "{}", res.message);
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestFetchOpenDesignUsage_EndToEnd
#[tokio::test]
async fn end_to_end() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/api/v1/workspaces" => Reply::json(r#"{"items":[{"workspaceId":"ws-123","name":"default"}]}"#),
        "/api/v1/workspaces/ws-123/billing/preflight" => Reply::json(
            r#"{"workspaceId":"ws-123","codingPlan":{"eligible":true,"tier":"pro","windows":[
                {"usedCredits":"12.5","limitCredits":"50","durationSeconds":86400,"resetsAt":1733000000000},
                {"usedCredits":"100","limitCredits":"200","durationSeconds":604800,"resetsAt":1733086400000}]},
                "balanceUsd":7.25}"#,
        ),
        _ => Reply::status(404),
    })
    .await;
    let res = fetch_open_design_usage(
        &client(),
        &od(&mock.url),
        &json!({"apiKey":"vela_ctrl_live_abc","providerSpecificData":{"controlKey":"vela_ctrl_live_abc"}}),
    )
    .await;
    assert_eq!(mock.calls_to("/api/v1/workspaces").len(), 1);
    let preflight = mock.calls_to("/api/v1/workspaces/ws-123/billing/preflight");
    assert_eq!(preflight.len(), 1);
    for seen in mock.calls() {
        assert_eq!(seen.header("authorization"), "Bearer vela_ctrl_live_abc");
    }
    assert_eq!(preflight[0].header("x-vela-workspace-id"), "ws-123");
    assert_eq!(res.plan, "Design Plan Pro");
    let row = &res.quotas["1 days"];
    assert_eq!(row["used"].as_f64(), Some(12.5));
    assert_eq!(row["total"].as_f64(), Some(50.0));
    assert_eq!(row["remainingPercentage"].as_f64(), Some(25.0));
    assert_eq!(res.extra["balance"], "$7.25");
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestFetchOpenDesignUsage_401_Message
#[tokio::test]
async fn unauthorized_message() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/api/v1/workspaces" => Reply::json(r#"{"items":[{"workspaceId":"ws-123"}]}"#),
        _ => Reply::status(401),
    })
    .await;
    let res = fetch_open_design_usage(&client(), &od(&mock.url), &data("vela_ctrl_live_abc")).await;
    assert!(!res.message.is_empty());
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestFetchOpenDesignUsage_IneligiblePlan
#[tokio::test]
async fn ineligible_plan() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/api/v1/workspaces" => Reply::json(r#"{"items":[{"workspaceId":"ws-123"}]}"#),
        _ => Reply::json(
            r#"{"workspaceId":"ws-123","codingPlan":{"eligible":false,"windows":[]},"balanceUsd":0}"#,
        ),
    })
    .await;
    let res = fetch_open_design_usage(&client(), &od(&mock.url), &data("vela_ctrl_live_abc")).await;
    assert!(res.message.contains("wallet balance"), "{}", res.message);
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestFetchOpenDesignUsage_PinnedWorkspaceSkipsList
#[tokio::test]
async fn pinned_workspace_skips_list() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/api/v1/workspaces" => {
            Reply::json(r#"{"items":[{"workspaceId":"ws-other"},{"workspaceId":"ws-pinned"}]}"#)
        }
        "/api/v1/workspaces/ws-pinned/billing/preflight" => Reply::json(
            r#"{"workspaceId":"ws-pinned","codingPlan":{"eligible":true,"windows":[{"usedCredits":"1","limitCredits":"4","durationSeconds":18000,"resetsAt":1733000000000}]}}"#,
        ),
        _ => Reply::status(404),
    })
    .await;
    let res = fetch_open_design_usage(
        &client(),
        &od(&mock.url),
        &json!({"providerSpecificData":{"controlKey":"vela_ctrl_live_abc","opendesignWorkspaceId":"ws-pinned"}}),
    )
    .await;
    assert!(mock.calls_to("/api/v1/workspaces").is_empty());
    assert_eq!(
        mock.calls_to("/api/v1/workspaces/ws-pinned/billing/preflight")
            .len(),
        1
    );
    assert!(res.quotas.contains_key("5 hours"), "{:?}", res.quotas);
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestFetchOpenDesignUsage_AmbiguousWorkspaceRefused
#[tokio::test]
async fn ambiguous_workspace_refused() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/api/v1/workspaces" => {
            Reply::json(r#"{"items":[{"workspaceId":"ws-personal"},{"workspaceId":"ws-team"}]}"#)
        }
        _ => Reply::status(404),
    })
    .await;
    let res = fetch_open_design_usage(&client(), &od(&mock.url), &data("vela_ctrl_live_abc")).await;
    assert_eq!(mock.calls().len(), 1, "preflight must not be called");
    assert!(
        res.message.contains("opendesignWorkspaceId"),
        "{}",
        res.message
    );
    assert!(res.message.contains("ws-personal") && res.message.contains("ws-team"));
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestFetchOpenDesignUsage_WorkspaceMismatchRefused
#[tokio::test]
async fn workspace_mismatch_refused() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/api/v1/workspaces" => Reply::json(r#"{"items":[{"workspaceId":"ws-123"}]}"#),
        _ => Reply::json(
            r#"{"workspaceId":"ws-someone-else","codingPlan":{"eligible":true,"windows":[{"usedCredits":"1","limitCredits":"4","durationSeconds":18000,"resetsAt":1733000000000}]}}"#,
        ),
    })
    .await;
    let res = fetch_open_design_usage(&client(), &od(&mock.url), &data("vela_ctrl_live_abc")).await;
    assert!(!res.message.is_empty());
    assert!(res.quotas.is_empty());
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestOpenDesignWorkspaceCacheTTL
#[tokio::test]
async fn workspace_cache_ttl() {
    let mock = serve(|_| Reply::json(r#"{"items":[{"workspaceId":"ws-cached"}]}"#)).await;
    let od = od(&mock.url);
    let c = client();
    assert_eq!(od.workspace(&c, "ctrl-1", "").await.unwrap(), "ws-cached");
    assert_eq!(od.workspace(&c, "ctrl-1", "").await.unwrap(), "ws-cached");
    assert_eq!(mock.calls().len(), 1, "second read is cached");
    let now = Instant::now();
    od.cache.lock().unwrap().insert(
        "ctrl-1".into(),
        WorkspaceEntry {
            id: "ws-cached".into(),
            at: now - WORKSPACE_TTL,
            expire: now - Duration::from_secs(1),
        },
    );
    assert_eq!(od.workspace(&c, "ctrl-1", "").await.unwrap(), "ws-cached");
    assert_eq!(mock.calls().len(), 2);
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestOpenDesignWorkspace_DifferentKeysAreIsolated
#[tokio::test]
async fn different_keys_are_isolated() {
    let mock = serve(|_| Reply::json(r#"{"items":[{"workspaceId":"ws-shared"}]}"#)).await;
    let od = od(&mock.url);
    let c = client();
    assert_eq!(od.workspace(&c, "ctrl-a", "").await.unwrap(), "ws-shared");
    assert_eq!(od.workspace(&c, "ctrl-b", "").await.unwrap(), "ws-shared");
    assert_eq!(mock.calls().len(), 2);
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestOpenDesignWorkspace_SingleItemResolves
#[tokio::test]
async fn single_item_resolves() {
    let mock = serve(|_| {
        Reply::json(
            r#"{"items":[{"workspaceId":" ws-trimmed "},{"workspaceId":""},{"name":"no id"}]}"#,
        )
    })
    .await;
    assert_eq!(
        od(&mock.url)
            .workspace(&client(), "ctrl-x", "")
            .await
            .unwrap(),
        "ws-trimmed"
    );
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestOpenDesignWorkspace_EmptyListRefused
#[tokio::test]
async fn empty_list_refused() {
    let mock = serve(|_| Reply::json(r#"{"items":[]}"#)).await;
    assert!(
        od(&mock.url)
            .workspace(&client(), "ctrl-x", "")
            .await
            .is_err()
    );
}

fn entry(at: Instant, expire: Instant) -> WorkspaceEntry {
    WorkspaceEntry {
        id: "ws".into(),
        at,
        expire,
    }
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestStoreOpenDesignWorkspace_IsBounded
#[test]
fn store_is_bounded() {
    let od = od("http://unused");
    let base = Instant::now();
    for i in 0..WORKSPACE_MAX + 10 {
        let at = base + Duration::from_secs(i as u64);
        od.store(&format!("ctrl-{i}"), entry(at, at + WORKSPACE_TTL));
    }
    let mut cache = od.cache.lock().unwrap();
    assert!(cache.len() <= WORKSPACE_MAX);
    assert!(!cache.contains_key("ctrl-0"), "oldest not evicted");
    assert!(
        !cache.contains_key("ctrl-9"),
        "last evicted insertion still cached"
    );
    assert!(
        cache.contains_key(&format!("ctrl-{}", WORKSPACE_MAX - 1)),
        "newest evicted"
    );
    // An expired entry is purged on store once the map is at the cap.
    cache.insert(
        "ctrl-expired".into(),
        entry(base, base - Duration::from_secs(1)),
    );
    store_entry(&mut cache, "ctrl-new", entry(base, base + WORKSPACE_TTL));
    assert!(!cache.contains_key("ctrl-expired"));
}

// go: internal/handlers/dashboard/usage_opendesign_test.go::TestStoreOpenDesignWorkspace_RefreshDoesNotEvict
#[test]
fn refresh_does_not_evict() {
    let od = od("http://unused");
    let base = Instant::now();
    for i in 0..WORKSPACE_MAX {
        let at = base + Duration::from_secs(i as u64);
        od.store(&format!("ctrl-{i}"), entry(at, at + WORKSPACE_TTL));
    }
    od.store("ctrl-0", entry(base, base + WORKSPACE_TTL));
    let cache = od.cache.lock().unwrap();
    assert_eq!(cache.len(), WORKSPACE_MAX);
    assert!(cache.contains_key("ctrl-1"));
}
