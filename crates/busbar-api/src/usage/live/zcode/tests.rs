use serde_json::json;

use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

fn objs(value: Value) -> Vec<Obj> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.as_object().cloned().unwrap())
        .collect()
}

fn start_plan(ent_id: &str) -> Value {
    json!({"name": "ZCode Start Plan", "entitlements": [{
        "entitlement_id": ent_id, "show_name": "GLM-5.3", "grant_units": 100, "capabilities": ["model:glm-5.3"]}]})
}

// go: internal/handlers/dashboard/usage_zcode_test.go::TestZcodeQuotaRows
#[test]
fn quota_rows_table() {
    let plans = objs(json!([{"name": "ZCode Start Plan", "entitlements": [{
        "entitlement_id": "ent_start", "show_name": "GLM-5.3", "grant_units": 1000, "capabilities": ["model:glm-5.3"]}]}]));
    let balances = objs(
        json!([{"entitlement_id": "ent_start", "total_units": 1000, "used_units": 250, "period_end": 1793548799}]),
    );
    let rows = quota_rows(&plans, &balances);
    let row = &rows["GLM-5.3 (Start Plan)"];
    assert_eq!(row["total"].as_f64(), Some(1000.0));
    assert_eq!(row["used"].as_f64(), Some(250.0));
    assert_eq!(row["remaining"].as_i64(), Some(75));
    assert_eq!(row["unit"], "tokens");
    assert_eq!(row["resetAt"], "2026-11-01T15:59:59Z");
    assert_eq!(row["model"], "glm-5.3");

    // plans with no balance row fall back to the grant as the total
    let plans = objs(
        json!([{"name": "ZCODE WEEKEND BUILD", "ends_at": 1793807999, "entitlements": [{
        "entitlement_id": "ent_weekend", "show_name": "GLM-5.3-Flash", "grant_units": 5000000, "capabilities": ["model:glm-5.3-flash"]}]}]),
    );
    let rows = quota_rows(&plans, &[]);
    let row = &rows["GLM-5.3-Flash (Weekend Build)"];
    assert_eq!(
        (
            row["total"].as_f64(),
            row["used"].as_f64(),
            row["remaining"].as_i64()
        ),
        (Some(5000000.0), Some(0.0), Some(100))
    );
    assert_eq!(row["resetAt"], "2026-11-04T15:59:59Z");
    assert_eq!(row["model"], "glm-5.3-flash");

    // a millisecond period_end is normalised, not multiplied twice
    let plans = objs(json!([start_plan("ent_ms")]));
    let balances = objs(
        json!([{"entitlement_id": "ent_ms", "total_units": 100, "used_units": 100, "period_end": 1793548799000u64}]),
    );
    let rows = quota_rows(&plans, &balances);
    let row = &rows["GLM-5.3 (Start Plan)"];
    assert_eq!(
        (row["resetAt"].as_str(), row["remaining"].as_i64()),
        (Some("2026-11-01T15:59:59Z"), Some(0))
    );

    // an exhausted bucket never reports a negative percentage
    let plans = objs(json!([start_plan("ent_over")]));
    let balances =
        objs(json!([{"entitlement_id": "ent_over", "total_units": 100, "used_units": 180}]));
    let rows = quota_rows(&plans, &balances);
    let row = &rows["GLM-5.3 (Start Plan)"];
    assert_eq!(
        (row["used"].as_f64(), row["remaining"].as_i64()),
        (Some(180.0), Some(0))
    );
}

// go: internal/handlers/dashboard/usage_zcode_test.go::TestZcodeQuotaRowsCollisionKeepsBothRows
#[test]
fn quota_rows_collision_keeps_both_rows() {
    let plans = objs(json!([{"name": "ZCode Start Plan", "entitlements": [
        {"entitlement_id": "ent_a", "show_name": "GLM-5.3", "grant_units": 100, "capabilities": ["model:glm-5.3"]},
        {"entitlement_id": "ent_b", "show_name": "GLM-5.3", "grant_units": 100, "capabilities": ["model:glm-5.3"]}]}]));
    let rows = quota_rows(&plans, &[]);
    assert_eq!(rows.len(), 2, "{rows:?}");
    for key in ["GLM-5.3 (Start Plan)", "GLM-5.3 (Start Plan) (2)"] {
        assert!(rows.contains_key(key), "missing {key}");
    }
}

const BALANCE: &str = r#"{"code":0,"data":{"plans":[{"name":"ZCode Start Plan","entitlements":[{"entitlement_id":"ent_start","show_name":"GLM-5.3","grant_units":1000,"capabilities":["model:glm-5.3"]}]}],"balances":[{"entitlement_id":"ent_start","total_units":1000,"used_units":250,"period_end":1793548799}]}}"#;
const CURRENT_ONLY: &str = r#"{"code":0,"data":{"plans":[{"name":"ZCode Start Plan","ends_at":1793548799,"entitlements":[{"entitlement_id":"ent_start","show_name":"GLM-5.3","grant_units":1000,"capabilities":["model:glm-5.3"]}]}]}}"#;

async fn fetch(mock: &Mock, jwt: &str) -> UsageResult {
    fetch_zcode_usage(&client(), &mock.url, jwt, "").await
}

// go: internal/handlers/dashboard/usage_zcode_test.go::TestFetchZcodeUsage
#[tokio::test]
async fn fetch_zcode_usage_cases() {
    // balance answer renders one quota row per model
    let mock = serve(|seen| match seen.path.as_str() {
        BALANCE_PATH => Reply::with_body(200, BALANCE),
        _ => Reply::with_body(200, r#"{"code":0,"data":{"plans":[]}}"#),
    })
    .await;
    let res = fetch(&mock, "plan.jwt.value").await;
    assert_eq!(res.message, "");
    assert_eq!(res.plan, "ZCode");
    assert_eq!(
        res.quotas["GLM-5.3 (Start Plan)"]["remaining"].as_i64(),
        Some(75)
    );
    let balance = &mock.calls_to(BALANCE_PATH)[0];
    assert!(
        !balance.header("x-device-mid").is_empty(),
        "the endpoint answers 3001 without it"
    );
    assert!(balance.query.contains("app_version="));

    // balance without plans falls back to the current definitions
    let mock = serve(|seen| match seen.path.as_str() {
        BALANCE_PATH => Reply::with_body(200, r#"{"code":0,"data":{}}"#),
        CURRENT_PATH => Reply::with_body(200, CURRENT_ONLY),
        _ => Reply::with_body(200, r#"{"code":0,"data":{"plans":[]}}"#),
    })
    .await;
    let res = fetch(&mock, "plan.jwt.value").await;
    assert!(res.quotas.contains_key("GLM-5.3 (Start Plan)"), "{res:?}");
    assert_eq!(
        mock.calls_to(CURRENT_PATH)[0].header("x-device-mid"),
        "",
        "the control face empties the payload"
    );

    // expired token asks for re-authorization
    let mock = serve(|_| Reply::with_body(401, r#"{"code":401,"msg":"unauthorized"}"#)).await;
    let res = fetch(&mock, "plan.jwt.value").await;
    assert_eq!(
        res.message,
        "ZCode authentication expired. Please re-authorize this connection."
    );
    assert!(res.bare);

    // a non-zero code inside HTTP 200 surfaces the envelope message
    let mock = serve(|_| Reply::with_body(200, r#"{"code":3001,"msg":"parameter error"}"#)).await;
    let res = fetch(&mock, "plan.jwt.value").await;
    assert_eq!(
        res.message,
        "ZCode connected. Unable to fetch usage: parameter error"
    );
    assert!(res.bare);

    // no stored token never reaches the network
    let mock = serve(|_| Reply::status(500)).await;
    let res = fetch(&mock, "").await;
    assert_eq!(res.message, "ZCode usage unavailable: no plan token stored");
    assert!(res.bare && mock.calls().is_empty());
}

// go: internal/handlers/dashboard/usage_zcode_test.go::TestFetchZcodeUsageClaimableWithNoGrants
#[tokio::test]
async fn claimable_with_no_grants() {
    let mock = serve(|seen| match seen.path.as_str() {
        BALANCE_PATH => Reply::with_body(200, r#"{"code":0,"data":{"plans":[],"balances":[]}}"#),
        CURRENT_PATH => Reply::with_body(200, r#"{"code":0,"data":{"plans":[]}}"#),
        PREVIEW_PATH => Reply::with_body(200,
            r#"{"code":0,"data":{"plans":[{"plan_id":"plan-weekend","name":"ZCODE WEEKEND BUILD","description":"GLM-5.4 quota","priority":10,
                "entitlements":[{"grant_units":100000000,"capabilities":["model:glm-5.4"],"period":"one_time"}]}]}}"#),
        _ => Reply::status(404),
    })
    .await;
    let res = fetch(&mock, "plan.jwt").await;
    assert!(res.quotas.is_empty());
    let claimable = res.extra["claimable"].as_array().expect("claimable");
    assert_eq!(claimable.len(), 1);
    assert_eq!(claimable[0]["name"], "Weekend Build");
    assert_eq!(claimable[0]["totalTokens"].as_f64(), Some(100000000.0));
    // The tracker badge reads claimable: it must survive to_response on the empty-quotas path.
    assert_eq!(
        res.to_response()["claimable"].as_array().map(Vec::len),
        Some(1)
    );
}

// go: internal/handlers/dashboard/usage_zcode_test.go::TestZcodePlanRowsSplitsDefinitionsFromBalances
#[test]
fn plan_rows_split_definitions_from_balances() {
    let data = json!({"plans":[{"name":"p"}],"balances":[{"entitlement_id":"e"},{"entitlement_id":"f"}],"ignored":"x"});
    let (plans, balances) = plan_rows(data.as_object());
    assert_eq!((plans.len(), balances.len()), (1, 2));
}

// go: internal/handlers/dashboard/usage_zcode_claim_test.go::TestZcodeClaimable
#[tokio::test]
async fn claimable_parses_the_preview() {
    let mock = serve(|seen| {
        if seen.path != PREVIEW_PATH
            || seen.header("authorization") != "Bearer plan.jwt"
            || seen.header("x-device-mid").is_empty()
            || !seen.query.contains("app_version")
        {
            return Reply::status(400);
        }
        Reply::with_body(200, r#"{"code":0,"data":{"plans":[
            {"plan_id":"plan-weekend","name":"ZCODE WEEKEND BUILD","description":"GLM-5.4 quota","priority":10,
             "entitlements":[{"grant_units":100000000,"allowance_day":0,"period":"ONE_TIME"}]},
            {"plan_id":"","name":"no id"},
            {"plan_id":"plan-daily","name":"ZCode Start Plan","entitlements":[{"grant_units":1000,"allowance_day":200,"period":"DAILY"}]}]}}"#)
    })
    .await;
    let got = claimable_plans(&client(), &mock.url, "plan.jwt", "")
        .await
        .expect("preview");
    assert_eq!(got.len(), 2, "the id-less plan is skipped: {got:?}");
    assert_eq!(
        (got[0].plan_id.as_str(), got[0].name.as_str()),
        ("plan-weekend", "Weekend Build")
    );
    assert_eq!(got[0].total_tokens, 100000000.0);
    assert_eq!(got[0].period, "one_time");
    assert_eq!(
        (got[1].allowance_day, got[1].period.as_str()),
        (200.0, "daily")
    );
}

// go: internal/handlers/dashboard/usage_zcode_claim_test.go::TestZcodeClaim
#[tokio::test]
async fn claim_answers() {
    let ok = serve(|seen| {
        assert!(
            seen.method == "POST" && seen.path == CLAIM_PATH,
            "{} {}",
            seen.method,
            seen.path
        );
        assert!(
            !seen.header("x-zcode-app-version").is_empty() && !seen.header("x-platform").is_empty()
        );
        Reply::with_body(
            200,
            r#"{"code":0,"data":{"plan":{"plan_id":"plan-weekend","ends_at":1793807999}}}"#,
        )
    })
    .await;
    let (res, _, outcome) = claim_plan(&client(), &ok.url, "plan.jwt", "", "plan-weekend").await;
    assert!(
        outcome.is_ok() && res.claimed && res.plan_id == "plan-weekend",
        "{res:?}"
    );

    let failed =
        serve(|_| Reply::with_body(200, r#"{"code":1003,"msg":"plan already claimed"}"#)).await;
    let (res, _, outcome) =
        claim_plan(&client(), &failed.url, "plan.jwt", "", "plan-weekend").await;
    assert!(outcome.is_err() && !res.claimed);
    assert_eq!(
        (res.code, res.message.as_str()),
        (1003, "plan already claimed")
    );

    let expired = serve(|_| Reply::with_body(401, r#"{"code":401,"msg":"unauthorized"}"#)).await;
    let (_, status, outcome) =
        claim_plan(&client(), &expired.url, "plan.jwt", "", "plan-weekend").await;
    assert!(outcome.is_err());
    assert_eq!(status, 401);
}

#[test]
fn device_mid_is_a_stable_uuid_shape() {
    let mid = device_mid("");
    assert_eq!(mid, device_mid("  "));
    assert!(uuid::Uuid::parse_str(&mid).is_ok(), "{mid}");
    assert_eq!(device_mid(" dev-1 "), "dev-1");
}
