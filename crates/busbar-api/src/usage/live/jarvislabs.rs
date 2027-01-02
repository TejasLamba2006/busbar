//! Jarvislabs Token Factory usage and cost (`GET /v1/usage/models`).
use super::{
    Obj, UsageResult, snippet, usage_finite_num, usage_get, usage_json, usage_quota, usage_str,
};
use chrono::{Duration, Utc};
use reqwest::Client;
use serde_json::{Value, json};
const PLAN: &str = "Jarvislabs";
const USAGE_DAYS: i64 = 7;
pub(in crate::usage) struct JarvislabsUrls {
    pub base: String,
}
impl Default for JarvislabsUrls {
    fn default() -> Self {
        Self {
            base: "https://models.jarvislabs.net/v1".into(),
        }
    }
}
/// A usage figure with no published limit; `used` is null when the figure is missing.
fn unlimited_row(used: Option<f64>) -> Obj {
    let mut row = usage_quota(used.unwrap_or(0.0), 0.0, "");
    if used.is_none() {
        row.insert("used".into(), Value::Null);
    }
    row.insert("limitUnknown".into(), json!(true));
    row.insert("remainingPercentage".into(), json!(100));
    row.insert("unlimited".into(), json!(true));
    row
}
pub(super) async fn fetch_jarvislabs_usage(
    client: &Client,
    urls: &JarvislabsUrls,
    api_key: &str,
    base_override: &str,
) -> UsageResult {
    let key = api_key.trim();
    if key.is_empty() {
        return UsageResult::message("Jarvislabs API key not available. Add a key to view usage.");
    }
    let base = if base_override.trim().is_empty() {
        urls.base.trim()
    } else {
        base_override.trim()
    };
    let now = Utc::now();
    let start = (now - Duration::days(USAGE_DAYS - 1)).format("%Y-%m-%dT%H:%M:%SZ");
    let end = now.format("%Y-%m-%dT%H:%M:%SZ");
    // A compatible provider's base URL may point at the chat route itself.
    let base = base.trim_end_matches('/');
    let base = base.strip_suffix("/chat/completions").unwrap_or(base);
    let url = format!("{base}/usage/models?start={start}&end={end}&timezone=UTC&limit=100");
    let reply = match usage_get(
        client,
        &url,
        &[
            ("Authorization", format!("Bearer {key}")),
            ("Accept", "application/json".into()),
        ],
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return UsageResult::plan_message(PLAN, format!("Jarvislabs error: {error}")),
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::plan_message(
            PLAN,
            "Jarvislabs authentication failed. Check the API key.",
        );
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::plan_message(
            PLAN,
            format!(
                "Jarvislabs usage API error ({}){}",
                reply.status,
                snippet(&reply.body)
            ),
        );
    }
    let Some(data) = usage_json(&reply.body) else {
        return UsageResult::plan_message(PLAN, "Jarvislabs usage response was not JSON.");
    };
    let Some(raw_totals) = data.get("all_models").and_then(Value::as_object) else {
        return UsageResult::plan_message(
            PLAN,
            "Jarvislabs usage response did not include totals.",
        );
    };
    let totals = Value::Object(raw_totals.clone());
    let currency = usage_str(data.get("currency")).trim().to_uppercase();
    let cost_label = if currency.is_empty() {
        format!("Cost ({USAGE_DAYS}d)")
    } else {
        format!("Cost ({currency}, {USAGE_DAYS}d)")
    };
    let mut cost = unlimited_row(usage_finite_num(totals.get("total_cost")).map(|v| v.max(0.0)));
    if !currency.is_empty() {
        cost.insert("currency".into(), json!(currency));
    }
    let mut quotas = Obj::new();
    quotas.insert(cost_label, Value::Object(cost));
    quotas.insert(
        format!("Tokens ({USAGE_DAYS}d)"),
        Value::Object(unlimited_row(
            usage_finite_num(totals.get("total_tokens")).map(|v| v.max(0.0)),
        )),
    );
    quotas.insert(
        format!("Requests ({USAGE_DAYS}d)"),
        Value::Object(unlimited_row(
            usage_finite_num(totals.get("requests")).map(|v| v.max(0.0)),
        )),
    );
    UsageResult {
        plan: PLAN.into(),
        quotas,
        ..UsageResult::default()
    }
}
#[cfg(test)]
mod tests;
