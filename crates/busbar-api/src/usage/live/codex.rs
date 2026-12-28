//! Codex usage via `wham/usage`; the plan tier and its end date come from
//! `accounts/check`, which wham/usage never reports.

use busbar_chat::codexquota::{self, Endpoints, Window};
use reqwest::Client;
use serde_json::{Value, json};

use super::{Obj, UsageResult, jn};

pub(super) async fn fetch_codex_usage_for(
    client: &Client,
    endpoints: &Endpoints,
    access_token: &str,
    account_id: &str,
) -> UsageResult {
    if access_token.is_empty() {
        return UsageResult::message(
            "Codex access token not available. Please re-authorize the connection.",
        );
    }
    // The windows and the plan are independent reads; the plan read is
    // fail-open, an error only means no badge.
    let (usage, subscription) = tokio::join!(
        codexquota::fetch(client, endpoints, access_token),
        codexquota::fetch_subscription(client, endpoints, access_token, account_id),
    );
    let usage = match usage {
        Ok(usage) => usage,
        // A message with NO quotas key on a non-2xx, so the dashboard hides the table.
        Err(codexquota::Error::Status(status)) => {
            return UsageResult {
                message: format!("Codex connected. Usage API temporarily unavailable ({status})."),
                bare: true,
                ..UsageResult::default()
            };
        }
        Err(error) => return UsageResult::message(format!("Failed to fetch Codex usage: {error}")),
    };
    let mut quotas = Obj::new();
    for (key, window) in [
        ("session", &usage.session),
        ("weekly", &usage.weekly),
        ("review_session", &usage.review_session),
        ("review_weekly", &usage.review_weekly),
        ("spark_session", &usage.spark_session),
        ("spark_weekly", &usage.spark_weekly),
    ] {
        if let Some(window) = window {
            quotas.insert(key.into(), window_row(window));
        }
    }
    // The credit count must survive the empty-window path too.
    let mut extra = Obj::new();
    extra.insert(
        "resetCredits".into(),
        json!({"availableCount": usage.reset_credits}),
    );
    if let Ok(sub) = subscription {
        let expires_at = if sub.has_expiry() {
            sub.expires_at.map_or(Value::Null, |at| {
                json!(at.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            })
        } else {
            Value::Null
        };
        extra.insert(
            "subscription".into(),
            json!({"plan": sub.plan, "expiresAt": expires_at}),
        );
    }
    if quotas.is_empty() {
        return UsageResult {
            plan: usage.plan,
            message: "Codex connected, but no rate-limit windows were returned.".into(),
            extra,
            ..UsageResult::default()
        };
    }
    UsageResult {
        plan: usage.plan,
        quotas,
        extra,
        ..UsageResult::default()
    }
}

/// total is always 100 and `remaining` is explicit: the dashboard's codex
/// branch reads quota.remaining directly.
fn window_row(window: &Window) -> Value {
    json!({
        "used": jn(window.used_percent), "total": 100, "remaining": jn(window.remaining()),
        "resetAt": window.reset_at.map_or(Value::Null, |at| json!(at.format("%Y-%m-%dT%H:%M:%SZ").to_string())),
        "unlimited": false,
    })
}

#[cfg(test)]
mod tests;
