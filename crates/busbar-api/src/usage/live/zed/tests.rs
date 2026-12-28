use super::*;

// go: internal/handlers/dashboard/usage_zed_test.go::TestParseZedUsage
#[test]
fn parse_zed_usage_buckets() {
    let res = parse_zed_usage(
        br#"{"plan":{"plan_v3":"zed_pro","usage":{
            "edit_predictions":{"used":150,"limit":500},
            "model_requests":{"used":7,"limit":0}},
            "subscription_period":{"ended_at":"2026-12-01T00:00:00Z"},"trial_started_at":"2026-11-01T00:00:00Z"}}"#,
    );
    assert_eq!(res.plan, "Zed Pro (Trial active)");
    assert_eq!(
        res.quotas["Edit Predictions"]["remainingPercentage"].as_f64(),
        Some(70.0)
    );
    assert!(!res.quotas.contains_key("Hosted Model Requests"));
    assert!(res.message.contains("billed per token"), "{}", res.message);
}

// go: internal/handlers/dashboard/usage_zed_test.go::TestParseZedUsageUnlimitedAndOverdue
#[test]
fn parse_zed_usage_unlimited_and_overdue() {
    let res = parse_zed_usage(
        br#"{"plan":{"plan_v3":"zed_business","has_overdue_invoices":true,"usage":{
            "edit_predictions":{"used":10,"limit":"unlimited"},
            "model_requests":{"used":4,"limit":{"limited":100}}}}}"#,
    );
    let edit = &res.quotas["Edit Predictions"];
    assert_eq!(edit["unlimited"], true);
    assert_eq!(edit["remainingPercentage"].as_f64(), Some(100.0));
    assert_eq!(
        res.quotas["Hosted Model Requests"]["remainingPercentage"].as_f64(),
        Some(96.0)
    );
    assert!(res.message.contains("overdue invoices"), "{}", res.message);
}

#[test]
fn plan_label_title_cases_unknown_plans() {
    assert_eq!(format_plan_label("custom_team_plan"), "Custom Team Plan");
    assert_eq!(format_plan_label(""), "Zed");
}
