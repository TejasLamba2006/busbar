//! CodeBuddy (codebuddy-intl) credit packs from the billing meter.

use reqwest::{Client, Method};
use serde_json::{Value, json};

use super::{
    Obj, UsageResult, first_non_empty, jn, qoder, usage_do, usage_json, usage_num, usage_reset_time,
};

pub(super) const METER_URL: &str = "https://www.codebuddy.ai/v2/billing/meter/get-user-resource";

/// Prefers the precise string when it parses, else the plain number.
fn codebuddy_num(precise: Option<&Value>, plain: Option<&Value>) -> f64 {
    if let Some(Value::String(text)) = precise
        && let Ok(n) = text.trim().parse::<f64>()
        && n.is_finite()
    {
        return n;
    }
    usage_num(plain, 0.0)
}

fn cycle_end_ms(acc: &Obj) -> f64 {
    chrono::DateTime::parse_from_rfc3339(&usage_reset_time(acc.get("CycleEndTime")))
        .map_or(f64::INFINITY, |t| t.timestamp_millis() as f64)
}

fn reset_or_null(value: Option<&Value>) -> Value {
    let reset = usage_reset_time(value);
    if reset.is_empty() {
        Value::Null
    } else {
        json!(reset)
    }
}

pub(super) async fn fetch_codebuddy_intl_usage(
    client: &Client,
    url: &str,
    access_token: &str,
    api_key: &str,
) -> UsageResult {
    let token = first_non_empty(&[access_token, api_key]);
    if token.is_empty() {
        return UsageResult::message("CodeBuddy (codebuddy-intl) credential not available.");
    }
    let headers = [
        ("Authorization", format!("Bearer {token}")),
        ("User-Agent", "IDE/2.108.1 CodeBuddy/2.108.1".into()),
        ("X-Product", "SaaS".into()),
        ("X-IDE-Type", "IDE".into()),
        ("X-IDE-Name", "IDE".into()),
        ("X-Requested-With", "XMLHttpRequest".into()),
        ("X-Codebuddy-Request", "1".into()),
        ("Content-Type", "application/json".into()),
        ("Accept", "application/json".into()),
    ];
    let reply = match usage_do(client, Method::POST, url, &headers, Some(b"{}".to_vec())).await {
        Ok(reply) => reply,
        Err(error) => {
            return UsageResult::message(format!("CodeBuddy (codebuddy-intl) error: {error}"));
        }
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::message("CodeBuddy CN credential invalid or expired.");
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::message(format!("CodeBuddy CN quota API error ({}).", reply.status));
    }
    let Some(body) = usage_json(&reply.body) else {
        return UsageResult::message("CodeBuddy (codebuddy-intl) error: invalid JSON");
    };
    if usage_num(body.get("code"), -1.0) != 0.0 {
        let msg = body
            .get("msg")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .unwrap_or("unknown");
        return UsageResult::message(format!("CodeBuddy CN quota error: {msg}"));
    }
    let accounts: Vec<&Value> = body
        .get("data")
        .and_then(|d| d.get("Response"))
        .and_then(|r| r.get("Data"))
        .and_then(|d| d.get("Accounts"))
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    if accounts.is_empty() {
        return UsageResult::message("CodeBuddy CN connected. No credit package found.");
    }
    let (mut refills, mut bonuses): (Vec<&Obj>, Vec<&Obj>) = (Vec::new(), Vec::new());
    for acc in accounts.iter().filter_map(|a| a.as_object()) {
        if qoder::codebuddy_is_refill(acc) {
            refills.push(acc)
        } else {
            bonuses.push(acc)
        }
    }
    let by_end = |a: &&Obj, b: &&Obj| cycle_end_ms(a).total_cmp(&cycle_end_ms(b));
    refills.sort_by(by_end);
    bonuses.sort_by(by_end);
    let mut quotas = Obj::new();
    let mut seen = std::collections::HashMap::<&str, usize>::new();
    for acc in &refills {
        let base = qoder::codebuddy_cadence(acc);
        let count = seen.entry(base).or_default();
        *count += 1;
        let name = if *count > 1 {
            format!("{base} {count}")
        } else {
            base.to_owned()
        };
        quotas.insert(
            name,
            json!({
                "used": jn(codebuddy_num(acc.get("CycleCapacityUsedPrecise"), acc.get("CycleCapacityUsed"))),
                "total": jn(codebuddy_num(acc.get("CycleCapacitySizePrecise"), acc.get("CycleCapacitySize"))),
                "resetAt": reset_or_null(acc.get("CycleEndTime")), "unlimited": false, "recurring": true,
            }),
        );
    }
    for (i, acc) in bonuses.iter().enumerate() {
        quotas.insert(
            format!("Bonus Pack {}", i + 1),
            json!({
                "used": jn(codebuddy_num(acc.get("CapacityUsedPrecise"), acc.get("CapacityUsed"))),
                "total": jn(codebuddy_num(acc.get("CapacitySizePrecise"), acc.get("CapacitySize"))),
                "resetAt": reset_or_null(acc.get("CycleEndTime")), "unlimited": false, "recurring": false,
            }),
        );
    }
    let empty = Obj::new();
    let base = refills
        .first()
        .copied()
        .or_else(|| accounts.first().and_then(|a| a.as_object()))
        .unwrap_or(&empty);
    let text = |key: &str| base.get(key).and_then(Value::as_str).unwrap_or_default();
    let plan = if !text("PackageName").is_empty() {
        text("PackageName")
    } else if !text("SubProductName").is_empty() {
        text("SubProductName")
    } else {
        "CodeBuddy"
    };
    UsageResult {
        plan: plan.into(),
        quotas,
        ..UsageResult::default()
    }
}
