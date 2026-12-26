//! Qoder / Qoder CN / Qoder Team quota and CodeBuddy cadence helpers.

use reqwest::Client;
use serde_json::{Value, json};

use super::{
    Obj, UsageResult, jn, usage_finite_num, usage_get, usage_json, usage_num, usage_reset_time,
};

pub(super) const USAGE_URL: &str = "https://openapi.qoder.sh/api/v2/quota/usage";
pub(super) const USAGE_URL_CN: &str = "https://openapi.qoder.com.cn/api/v2/quota/usage";

fn bare(message: impl Into<String>) -> UsageResult {
    UsageResult {
        message: message.into(),
        bare: true,
        ..UsageResult::default()
    }
}

/// Reads the provider's own openapi host so Qoder and Qoder CN each report their own quota.
pub(super) async fn fetch_qoder_usage_at(
    client: &Client,
    access_token: &str,
    url: &str,
) -> UsageResult {
    let token = access_token.trim();
    if token.is_empty() {
        return bare("Qoder usage unavailable: no access token");
    }
    let reply = match usage_get(
        client,
        url,
        &[
            ("Authorization", format!("Bearer {token}")),
            ("Accept", "application/json".into()),
        ],
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return bare(format!("Qoder connected. Unable to fetch usage: {error}")),
    };
    if reply.status == 401 || reply.status == 403 {
        // Device tokens cannot be refreshed, so re-authorizing is the only way back.
        return UsageResult {
            plan: "Qoder".into(),
            message: "Qoder authentication expired. Please re-authorize this connection.".into(),
            bare: true,
            ..UsageResult::default()
        };
    }
    if !(200..300).contains(&reply.status) {
        return bare(format!(
            "Qoder connected. Usage fetch returned {}.",
            reply.status
        ));
    }
    let Some(body) = usage_json(&reply.body) else {
        return bare("Qoder connected. Usage response was not JSON.");
    };
    let expires_ms = usage_num(body.get("expiresAt"), 0.0).max(0.0);
    let reset_at = if expires_ms > 0.0 {
        chrono::DateTime::from_timestamp_millis(expires_ms as i64)
            .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let section = |key: &str| {
        body.get(key)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let unit = |m: &Obj| match m.get("unit").and_then(Value::as_str) {
        Some(unit) if !unit.is_empty() => unit.to_owned(),
        _ => "credits".to_owned(),
    };
    let row = |m: &Obj| {
        json!({
            "total": jn(usage_num(m.get("total"), 0.0)), "used": jn(usage_num(m.get("used"), 0.0)),
            "remaining": jn(usage_num(m.get("remaining"), 0.0)), "unit": unit(m), "resetAt": reset_at,
        })
    };
    let (user, org, add_on) = (
        section("userQuota"),
        section("orgResourcePackage"),
        section("addOnQuota"),
    );
    let mut quotas = Obj::new();
    quotas.insert("user".into(), row(&user));
    quotas.insert("organization".into(), row(&org));
    let add_on_total = usage_num(add_on.get("total"), 0.0);
    if add_on_total > 0.0 {
        let mut entry = json!({
            "total": jn(add_on_total), "used": jn(usage_num(add_on.get("used"), 0.0)),
            "remaining": jn(usage_num(add_on.get("remaining"), 0.0)), "unit": unit(&add_on),
            "resetAt": "", "neverExpires": false,
        });
        if let Some(url) = add_on
            .get("detailUrl")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
        {
            entry["detailUrl"] = json!(url);
        }
        quotas.insert("addOn".into(), entry);
    }
    let mut extra = Obj::new();
    extra.insert(
        "totalUsagePercentage".into(),
        jn(usage_num(body.get("totalUsagePercentage"), 0.0)),
    );
    if let Some(exceeded) = body.get("isQuotaExceeded").and_then(Value::as_bool) {
        extra.insert("isQuotaExceeded".into(), json!(exceeded));
    }
    if expires_ms > 0.0 {
        extra.insert("expiresAt".into(), jn(expires_ms));
    }
    UsageResult {
        quotas,
        extra,
        ..UsageResult::default()
    }
}

/// Parsed `CycleEndTime` in unix ms; infinite when absent or unparseable.
fn codebuddy_cycle_end_ms(acc: &Obj) -> f64 {
    let end = usage_reset_time(acc.get("CycleEndTime"));
    chrono::DateTime::parse_from_rfc3339(&end)
        .map_or(f64::INFINITY, |t| t.timestamp_millis() as f64)
}

/// `DeductionEndTime` is unix ms; a gap over two days past the cycle end marks a refill pack.
pub(super) fn codebuddy_is_refill(acc: &Obj) -> bool {
    let cycle_end = codebuddy_cycle_end_ms(acc);
    let Some(deduction_end) = usage_finite_num(acc.get("DeductionEndTime")) else {
        return false;
    };
    !cycle_end.is_infinite() && deduction_end - cycle_end > (2 * 24 * 60 * 60 * 1000) as f64
}

pub(super) fn codebuddy_cadence(acc: &Obj) -> &'static str {
    let start = usage_reset_time(acc.get("CycleStartTime"));
    let end = usage_reset_time(acc.get("CycleEndTime"));
    if let (Ok(start), Ok(end)) = (
        chrono::DateTime::parse_from_rfc3339(&start),
        chrono::DateTime::parse_from_rfc3339(&end),
    ) {
        let days = (end - start).num_milliseconds() as f64 / 86_400_000.0;
        if days <= 1.5 {
            return "Daily";
        }
        if days <= 10.0 {
            return "Weekly";
        }
    }
    "Monthly"
}

#[cfg(test)]
mod tests;
