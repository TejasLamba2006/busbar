//! OpenRouter credits, budget and daily free requests.

use reqwest::Client;
use serde_json::Value;

use super::{
    Obj, UsageResult, snippet, usage_finite_num, usage_get, usage_json, usage_num, usage_quota,
    usage_reset_time,
};

const PLAN: &str = "OpenRouter";

pub(in crate::usage) struct OpenRouterUrls {
    pub key: String,
    pub credits: String,
}

impl Default for OpenRouterUrls {
    fn default() -> Self {
        Self {
            key: "https://openrouter.ai/api/v1/key".into(),
            credits: "https://openrouter.ai/api/v1/credits".into(),
        }
    }
}

pub(super) async fn fetch_openrouter_usage(
    client: &Client,
    urls: &OpenRouterUrls,
    api_key: &str,
) -> UsageResult {
    let key = api_key.trim();
    if key.is_empty() {
        return UsageResult::message("OpenRouter API key not available. Add a key to view usage.");
    }
    let headers = [
        ("Authorization", format!("Bearer {key}")),
        ("Accept", "application/json".into()),
    ];
    let reply = match usage_get(client, &urls.key, &headers).await {
        Ok(reply) => reply,
        Err(error) => return UsageResult::plan_message(PLAN, format!("OpenRouter error: {error}")),
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::plan_message(
            PLAN,
            "OpenRouter authentication failed. Check the API key.",
        );
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::plan_message(
            PLAN,
            format!(
                "OpenRouter usage API error ({}){}",
                reply.status,
                snippet(&reply.body)
            ),
        );
    }
    let Some(data) = usage_json(&reply.body).and_then(|body| body.get("data")?.as_object().cloned())
    else {
        return UsageResult::plan_message(PLAN, "OpenRouter usage response was not JSON.");
    };

    let mut quotas = Obj::new();
    if data.get("is_free_tier") != Some(&Value::Bool(true)) {
        if let Some(row) = fetch_credits(client, &urls.credits, &headers).await {
            quotas.insert("Credits (USD)".into(), Value::Object(row));
        }
        // A key without a spending limit has no budget to run down.
        if let Some(budget) = data.get("effective_budget").and_then(Value::as_object)
            && let Some(limit) = usage_finite_num(budget.get("limit_usd"))
        {
            let reset = usage_reset_time(budget.get("resets_at"));
            let row = usage_quota(usage_num(budget.get("spend_usd"), 0.0), limit, &reset);
            quotas.insert("Budget (USD)".into(), Value::Object(row));
        }
    }
    // Reported for free and paid keys; the counter restarts at midnight UTC.
    if let Some(free) = data.get("free_model_daily_requests").and_then(Value::as_object)
        && let Some(limit) = usage_finite_num(free.get("limit"))
    {
        let row = usage_quota(usage_num(free.get("used"), 0.0), limit, &next_utc_midnight());
        quotas.insert("Free requests".into(), Value::Object(row));
    }
    if quotas.is_empty() {
        return UsageResult::plan_message(
            PLAN,
            "OpenRouter connected. No quota data reported for this key.",
        );
    }
    UsageResult {
        plan: PLAN.into(),
        quotas,
        ..UsageResult::default()
    }
}

/// The account's balance; a failure only drops the row.
async fn fetch_credits(client: &Client, url: &str, headers: &[(&str, String)]) -> Option<Obj> {
    let reply = usage_get(client, url, headers).await.ok()?;
    if !(200..300).contains(&reply.status) {
        return None;
    }
    let body = usage_json(&reply.body)?;
    let data = body.get("data")?;
    let total = usage_finite_num(data.get("total_credits"))?;
    Some(usage_quota(usage_num(data.get("total_usage"), 0.0), total, ""))
}

fn next_utc_midnight() -> String {
    (chrono::Utc::now().date_naive() + chrono::Days::new(1))
        .format("%Y-%m-%dT00:00:00Z")
        .to_string()
}

#[cfg(test)]
mod tests;
