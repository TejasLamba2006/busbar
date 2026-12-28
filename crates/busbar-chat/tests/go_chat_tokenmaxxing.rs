mod common;

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Duration, TimeZone, Utc};
use common::{Reply, call, chat, fixture, spawn_mock};
use busbar_chat::quota::QuotaWindow;
use busbar_chat::tokenmaxxing::{
    apply_tokenmaxxing_routing, clear_tokenmaxxing_cache, order_by_tokenmaxxing_scores,
    score_quotas,
};
use serde_json::json;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
        .single()
        .expect("fixed date")
}

fn window(name: &str, remaining: Option<f64>, reset_in_days: Option<i64>) -> QuotaWindow {
    QuotaWindow {
        name: name.into(),
        remaining_percentage: remaining,
        reset_at: reset_in_days.map(|days| now() + Duration::days(days)),
        ..QuotaWindow::default()
    }
}

// go: internal/handlers/chat/tokenmaxxing_test.go::TestScoreQuotas_AnchorPicking
#[test]
fn score_quotas_anchor_picking() {
    let quotas = [
        window("daily", Some(80.0), Some(10)),
        window("monthly quota", Some(50.0), Some(5)),
    ];
    assert_eq!(score_quotas(&quotas, now()), Some(50.0 / 5.0));
}

// go: internal/handlers/chat/tokenmaxxing_test.go::TestScoreQuotas_FallbackLatestReset
#[test]
fn score_quotas_fallback_latest_reset() {
    let quotas = [
        window("window1", Some(60.0), Some(2)),
        window("window2", Some(40.0), Some(10)),
    ];
    assert_eq!(score_quotas(&quotas, now()), Some(40.0 / 10.0));
}

// go: internal/handlers/chat/tokenmaxxing_test.go::TestScoreQuotas_DerivePercentage
#[test]
fn score_quotas_derive_percentage() {
    let quotas = [QuotaWindow {
        name: "derived".into(),
        used: Some(25.0),
        total: Some(100.0),
        reset_at: Some(now() + Duration::days(5)),
        ..QuotaWindow::default()
    }];
    assert_eq!(score_quotas(&quotas, now()), Some(75.0 / 5.0));
}

// go: internal/handlers/chat/tokenmaxxing_test.go::TestScoreQuotas_ZeroQuota
#[test]
fn score_quotas_zero_quota() {
    assert_eq!(
        score_quotas(&[window("exhausted", Some(0.0), None)], now()),
        Some(0.0)
    );
}

// go: internal/handlers/chat/tokenmaxxing_test.go::TestOrderByTokenmaxxingScores_Ordering
#[test]
fn order_by_tokenmaxxing_scores_ordering() {
    let models: Vec<String> = ["modelA", "modelB", "modelC", "modelD"]
        .map(String::from)
        .into();
    let scores = HashMap::from([
        ("modelA".to_owned(), Some(2.0)),
        ("modelB".to_owned(), None),
        ("modelC".to_owned(), Some(0.0)),
        ("modelD".to_owned(), Some(5.0)),
    ]);
    assert_eq!(
        order_by_tokenmaxxing_scores(&models, &scores),
        ["modelD", "modelA", "modelB", "modelC"]
    );
}

// go: internal/handlers/chat/tokenmaxxing_test.go::TestApplyTokenmaxxingRouting_QuotaOrdering
#[test]
fn apply_tokenmaxxing_routing_quota_ordering() {
    clear_tokenmaxxing_cache();
    let f = fixture();
    f.exec("DELETE FROM providerConnections", vec![]);
    f.insert_conn(
        "deepseek",
        "conn-ds",
        1,
        r#"{"quotas":{"monthly":{"remainingPercentage":90,"resetAt":"2026-02-01T00:00:00Z"}}}"#,
    );
    f.insert_conn(
        "openai",
        "conn-oa",
        1,
        r#"{"quotas":{"monthly":{"remainingPercentage":10,"resetAt":"2026-02-01T00:00:00Z"}}}"#,
    );
    let models = vec![
        "openai/gpt-4o".to_owned(),
        "deepseek/deepseek-chat".to_owned(),
    ];
    let ordered = apply_tokenmaxxing_routing(&f.repo, &models);
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0], "deepseek/deepseek-chat", "higher quota first");
}

// go: internal/handlers/chat/tokenmaxxing_test.go::TestComboTokenmaxxing_DrivesWiringEndToEnd
#[tokio::test]
async fn combo_tokenmaxxing_drives_wiring_end_to_end() {
    clear_tokenmaxxing_cache();
    let first_hit = Arc::new(parking_lot::Mutex::new(String::new()));
    let hit = |name: &'static str, first: Arc<parking_lot::Mutex<String>>| {
        move |_: usize, _: &serde_json::Value| {
            let mut first = first.lock();
            if first.is_empty() {
                *first = name.to_owned();
            }
            Reply::ok(&format!("from {name}"))
        }
    };
    let openai = spawn_mock(hit("openai", first_hit.clone())).await;
    let deepseek = spawn_mock(hit("deepseek", first_hit.clone())).await;
    let f = fixture();
    f.exec("DELETE FROM providerConnections", vec![]);
    let quota = |remaining: i64| json!({"remainingPercentage": remaining, "resetAt": "2026-02-01T00:00:00Z"});
    for (provider, id, priority, url, remaining) in [
        ("openai", "conn-oa", 1, &openai.url, 10),
        ("deepseek", "conn-ds", 2, &deepseek.url, 90),
    ] {
        let data = json!({"apiKey": format!("sk-{id}"), "baseUrl": url, "allowPrivateNetworking": true, "quotas": {"monthly": quota(remaining)}});
        f.insert_conn(provider, id, priority, &data.to_string());
    }
    f.combo(
        "tokenmaxxing-combo",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );
    f.raw_settings(r#"{"comboStrategies":{"tokenmaxxing-combo":{"strategy":"tokenmaxxing"}}}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("tokenmaxxing-combo")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        *first_hit.lock(),
        "deepseek",
        "tokenmaxxing must dispatch deepseek first even though openai is listed first"
    );
    assert!(body.contains("from deepseek"), "{body}");
}
