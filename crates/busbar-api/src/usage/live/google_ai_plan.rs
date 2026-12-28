//! Google AI Ultra plan quota: `GET {base}/{model}:getUsagePerUserQuota` per catalog model (Go `usage_google_ai_plan.go`).

use reqwest::Client;
use serde_json::{Value, json};

use super::{Obj, UsageResult, jn, usage_get, usage_reset_time};

pub(super) const QUOTA_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1alpha/models";
const PLAN: &str = "Google AI Ultra";
const USER_AGENT: &str = "opencode/2.5.1";
const BASE: f64 = 100.0;

const MODELS: [(&str, &str); 5] = [
    ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
    ("gemini-4-neon", "Gemini 4 Neon"),
    ("gemini-4-carbon", "Gemini 4 Carbon"),
    ("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"),
    ("gemini-flash-lite-latest", "Gemini Flash-Lite Latest"),
];

/// A percentage that arrives as a string still reads as a remaining fraction; anything else is spent.
fn remaining_percent(value: Option<&Value>) -> f64 {
    let raw = match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    };
    raw.clamp(0.0, BASE)
}

pub(super) async fn fetch_google_ai_plan_usage(
    client: &Client,
    base_url: &str,
    access_token: &str,
) -> UsageResult {
    if access_token.trim().is_empty() {
        return UsageResult::plan_message(PLAN, "Google AI Ultra access token not available.");
    }
    let headers = [
        ("Accept", "application/json".to_owned()),
        ("Authorization", format!("Bearer {access_token}")),
        ("User-Agent", USER_AGENT.to_owned()),
    ];
    let mut quotas = Obj::new();
    let mut bad_status = 0;
    for (id, name) in MODELS {
        let Ok(reply) = usage_get(
            client,
            &format!("{base_url}/{id}:getUsagePerUserQuota"),
            &headers,
        )
        .await
        else {
            continue;
        };
        if reply.status != 200 {
            if reply.status == 401 || bad_status == 0 {
                bad_status = reply.status;
            }
            continue;
        }
        let Ok(parsed) = serde_json::from_slice::<Value>(&reply.body) else {
            continue;
        };
        for item in parsed
            .get("quotaItems")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let remaining = remaining_percent(item.get("remainingPercentage"));
            let kind = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let (key, label) = if kind.is_empty() || kind == "tokens" {
                (id.to_owned(), name.to_owned())
            } else {
                (format!("{id}:{kind}"), format!("{name} ({kind})"))
            };
            quotas.insert(
                key,
                json!({
                    "name": label,
                    "used": jn(BASE - remaining),
                    "total": jn(BASE),
                    "remaining": jn(remaining),
                    "remainingPercentage": jn(remaining),
                    "resetAt": usage_reset_time(item.get("resetTime")),
                    "unlimited": false,
                }),
            );
        }
    }
    if !quotas.is_empty() {
        return UsageResult {
            plan: PLAN.into(),
            quotas,
            ..UsageResult::default()
        };
    }
    UsageResult::plan_message(
        PLAN,
        match bad_status {
            401 => "Google AI Ultra authentication failed. Reconnect the account.".to_owned(),
            403 => "This Google account doesn't have an eligible Google AI Ultra plan.".to_owned(),
            0 => "Google AI Ultra returned no quota data.".to_owned(),
            status => format!("Google AI Ultra quota error ({status})."),
        },
    )
}

#[cfg(test)]
mod tests;
