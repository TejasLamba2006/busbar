//! Zed account plan and usage buckets: `GET /client/users/me` with the
//! layer-1 `{user_id} {access_token}` auth header. A `model_requests` limit of
//! 0 means token billing, not a zero request quota.

use reqwest::Client;
use serde_json::Value;

use super::{Obj, UsageResult, jn, psd_str, usage_get, usage_quota, usage_reset_time};

pub(super) const CLOUD_BASE_URL: &str = "https://cloud.zed.dev";

pub(super) async fn fetch_zed_usage(
    client: &Client,
    base_url: &str,
    access_token: &str,
    psd: &Obj,
) -> UsageResult {
    let user_id = psd_str(psd, &["userId"]);
    if access_token.is_empty() {
        return UsageResult::message(
            "Zed access token not available. Re-connect Zed to view quota.",
        );
    }
    if user_id.is_empty() {
        return UsageResult::message(
            "Zed credential is missing user id. Re-connect Zed to view quota.",
        );
    }
    let mut headers = vec![
        ("Accept", "application/json".to_owned()),
        (
            "Authorization",
            format!("{user_id} {}", access_token.trim()),
        ),
    ];
    let system_id = psd_str(psd, &["systemId"]);
    if !system_id.is_empty() {
        headers.push(("x-zed-system-id", system_id));
    }
    let reply = match usage_get(client, &format!("{base_url}/client/users/me"), &headers).await {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("Zed error: {error}")),
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::message(
            "Zed authentication failed. Sign in again from the dashboard or Zed editor.",
        );
    }
    if reply.status != 200 {
        return UsageResult::message(format!("Zed error: upstream returned {}", reply.status));
    }
    parse_zed_usage(&reply.body)
}

pub(super) fn parse_zed_usage(raw: &[u8]) -> UsageResult {
    let doc = match serde_json::from_slice::<Value>(raw) {
        Ok(doc @ Value::Object(_)) => doc,
        Ok(_) => return UsageResult::message("Zed error: expected a JSON object"),
        Err(error) => return UsageResult::message(format!("Zed error: {error}")),
    };
    let plan = doc.get("plan").cloned().unwrap_or(Value::Null);
    let text = |key: &str| plan.get(key).and_then(Value::as_str).unwrap_or_default();
    let plan_id = [text("plan_v3"), text("plan_v2"), text("plan")]
        .into_iter()
        .find(|v| !v.trim().is_empty())
        .unwrap_or_default();
    let mut label = format_plan_label(plan_id);
    if !text("trial_started_at").is_empty() && !label.to_lowercase().contains("trial") {
        label.push_str(" (Trial active)");
    }
    let reset_at = usage_reset_time(plan.pointer("/subscription_period/ended_at"));
    let usage = plan.get("usage").and_then(Value::as_object);

    let mut quotas = Obj::new();
    let mut message = String::new();
    for (key, aliases, name) in [
        (
            "edit_predictions",
            ["edit_predictions", "editPredictions"],
            "Edit Predictions",
        ),
        (
            "model_requests",
            ["model_requests", "modelRequests"],
            "Hosted Model Requests",
        ),
    ] {
        let Some(slot) = aliases
            .iter()
            .find_map(|alias| usage.and_then(|u| u.get(*alias)))
        else {
            continue;
        };
        let Some(bucket) = slot.as_object() else {
            continue;
        };
        let used = usage_number(bucket.get("used"));
        let (limit, unlimited) = usage_limit(bucket.get("limit"));
        if key == "model_requests" && !unlimited && limit <= 0.0 {
            message = "Hosted AI models are billed per token (not request count). Edit Predictions are tracked below. Token spend is on dashboard.zed.dev.".into();
            continue;
        }
        let mut quota = usage_quota(used, limit, &reset_at);
        quota.insert("unlimited".into(), Value::Bool(unlimited));
        if unlimited {
            quota.insert("remainingPercentage".into(), jn(100.0));
        }
        quotas.insert(name.into(), Value::Object(quota));
    }
    if plan.get("has_overdue_invoices").and_then(Value::as_bool) == Some(true) {
        message = "This Zed account has overdue invoices. Usage may be blocked until billing is resolved.".into();
    }
    UsageResult {
        plan: label,
        quotas,
        message,
        ..UsageResult::default()
    }
}

fn format_plan_label(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "" => return "Zed".into(),
        "zed_free" => return "Zed Free".into(),
        "zed_pro" => return "Zed Pro".into(),
        "zed_pro_trial" => return "Zed Pro Trial".into(),
        "zed_student" => return "Zed Student".into(),
        "zed_business" => return "Zed Business".into(),
        _ => {}
    }
    raw.replace('_', " ")
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            let first = chars
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default();
            format!("{first}{}", chars.as_str().to_lowercase())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn usage_number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn usage_limit(value: Option<&Value>) -> (f64, bool) {
    match value {
        Some(Value::String(s)) if s.trim().eq_ignore_ascii_case("unlimited") => (0.0, true),
        Some(Value::Object(object)) => {
            if object.get("unlimited") == Some(&Value::Bool(true)) {
                (0.0, true)
            } else {
                (usage_number(object.get("limited")), false)
            }
        }
        other => (usage_number(other), false),
    }
}

#[cfg(test)]
mod tests;
