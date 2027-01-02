//! DeepSeek, DeepRelay and Synthetic balance/quota fetchers.

use reqwest::Client;
use serde_json::{Value, json};

use super::{
    Obj, UsageResult, jn, snippet, usage_finite_num, usage_get, usage_json, usage_num, usage_quota,
    usage_reset_time, usage_str,
};

pub(super) async fn fetch_deepseek_usage(client: &Client, url: &str, api_key: &str) -> UsageResult {
    let key = api_key.trim();
    if key.is_empty() {
        return UsageResult::message("DeepSeek API key not available. Add a key to view usage.");
    }
    let reply = match usage_get(
        client,
        url,
        &[
            ("Authorization", format!("Bearer {key}")),
            ("Accept", "application/json".into()),
        ],
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("DeepSeek error: {error}")),
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::plan_message(
            "DeepSeek",
            "DeepSeek authentication failed. Check the API key.",
        );
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::plan_message(
            "DeepSeek",
            format!(
                "DeepSeek balance API error ({}){}",
                reply.status,
                snippet(&reply.body)
            ),
        );
    }
    let Some(data) = usage_json(&reply.body) else {
        return UsageResult::message("DeepSeek balance response was not JSON.");
    };
    let mut quotas = Obj::new();
    for item in data
        .get("balance_infos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        let currency = usage_str(item.get("currency")).trim().to_uppercase();
        if currency.is_empty() {
            continue;
        }
        let raw = item
            .get("total_balance")
            .filter(|v| !v.is_null())
            .or_else(|| item.get("totalBalance"));
        let total = usage_num(raw, 0.0).max(0.0);
        quotas.insert(
            format!("Balance ({currency})"),
            json!({
                "used": 0, "total": jn(total),
                "remainingPercentage": if total > 0.0 { 100 } else { 0 },
                "resetAt": null, "unlimited": false, "isCreditBalance": true, "currency": currency,
            }),
        );
    }
    if quotas.is_empty() {
        return UsageResult::plan_message(
            "DeepSeek",
            "DeepSeek connected. No balance data returned.",
        );
    }
    let available = data.get("is_available") == Some(&json!(true))
        || data.get("isAvailable") == Some(&json!(true));
    UsageResult {
        plan: if available {
            "DeepSeek".into()
        } else {
            "DeepSeek (Insufficient Balance)".into()
        },
        quotas,
        ..UsageResult::default()
    }
}

pub(in crate::usage) struct DeepRelayUrls {
    pub balance: String,
    pub usage: String,
}

impl Default for DeepRelayUrls {
    fn default() -> Self {
        Self {
            balance: "https://api.deeprelay.ai/v1/billing/balance".into(),
            usage: "https://api.deeprelay.ai/v1/usage?bucket=day".into(),
        }
    }
}

pub(super) async fn fetch_deeprelay_usage(
    client: &Client,
    urls: &DeepRelayUrls,
    api_key: &str,
) -> UsageResult {
    const PLAN: &str = "DeepRelay";
    let key = api_key.trim();
    if key.is_empty() {
        return UsageResult::plan_message(
            PLAN,
            "DeepRelay API key not available. Add a key to view usage.",
        );
    }
    let headers = [
        ("Authorization", format!("Bearer {key}")),
        ("Accept", "application/json".into()),
    ];
    let reply = match usage_get(client, &urls.balance, &headers).await {
        Ok(reply) => reply,
        Err(error) => return UsageResult::plan_message(PLAN, format!("DeepRelay error: {error}")),
    };
    if reply.status == 401 {
        return UsageResult::plan_message(
            PLAN,
            "DeepRelay authentication failed. Check the API key.",
        );
    }
    if reply.status == 403 {
        // Keys are scope-limited: without billing:read the wallet is invisible.
        let slug = usage_json(&reply.body)
            .map(|b| usage_error_slug(&b))
            .unwrap_or_default();
        return UsageResult::plan_message(
            PLAN,
            if slug == "insufficient_scope" {
                "DeepRelay key is missing the billing:read scope needed to read the wallet."
            } else {
                "DeepRelay access forbidden for this API key."
            },
        );
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::plan_message(
            PLAN,
            format!(
                "DeepRelay balance API error ({}){}",
                reply.status,
                snippet(&reply.body)
            ),
        );
    }
    let Some(data) = usage_json(&reply.body) else {
        return UsageResult::plan_message(PLAN, "DeepRelay balance response was not JSON.");
    };
    let balance = usage_finite_num(data.get("balance_dollars"))
        .or_else(|| usage_finite_num(data.get("balance_cents")).map(|cents| cents / 100.0));
    let Some(balance) = balance else {
        return UsageResult::plan_message(
            PLAN,
            "DeepRelay balance response did not contain a balance.",
        );
    };
    let mut wallet = usage_quota(0.0, balance.max(0.0), "");
    wallet.insert("isCreditBalance".into(), json!(true));
    wallet.insert("currency".into(), json!("$"));
    let mut quotas = Obj::new();
    quotas.insert("Wallet Balance".into(), Value::Object(wallet));
    // Burn rate only means something when the account reports one.
    if let Some(burn_cents) = usage_finite_num(data.get("burn_cents_per_hour")).filter(|c| *c > 0.0)
    {
        quotas.insert(
            "Burn rate ($/h)".into(),
            Value::Object(unlimited_row(burn_cents / 100.0)),
        );
    }
    if let Some(spend) = fetch_deeprelay_spend(client, &urls.usage, &headers).await {
        quotas.insert("Spend (30d)".into(), Value::Object(spend));
    }
    UsageResult {
        plan: PLAN.into(),
        quotas,
        ..UsageResult::default()
    }
}

fn unlimited_row(used: f64) -> Obj {
    let mut row = usage_quota(used, 0.0, "");
    row.insert("remainingPercentage".into(), json!(100));
    row.insert("unlimited".into(), json!(true));
    row.insert("limitUnknown".into(), json!(true));
    row
}

/// Sums the per-day spend history. `None` for an empty or unreadable history:
/// rendering "0.00 spent" for an account with no records is misleading.
async fn fetch_deeprelay_spend(
    client: &Client,
    url: &str,
    headers: &[(&str, String)],
) -> Option<Obj> {
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        usage_get(client, url, headers),
    )
    .await
    .ok()?
    .ok()?;
    if !(200..300).contains(&reply.status) {
        return None;
    }
    let data = usage_json(&reply.body)?;
    let rows = data
        .get("data")
        .and_then(Value::as_array)
        .filter(|r| !r.is_empty())?;
    let total_cents: f64 = rows
        .iter()
        .filter_map(|row| usage_finite_num(row.get("cost_cents")))
        .sum();
    Some(unlimited_row(total_cents / 100.0))
}

/// Vendor error slug, so a refusal can say why the door closed.
fn usage_error_slug(body: &Obj) -> String {
    if let Some(error) = body.get("error").and_then(Value::as_object) {
        let code = usage_str(error.get("code"));
        return if code.is_empty() {
            usage_str(error.get("type"))
        } else {
            code
        }
        .to_owned();
    }
    usage_str(body.get("code")).to_owned()
}

pub(super) async fn fetch_synthetic_usage(
    client: &Client,
    url: &str,
    api_key: &str,
) -> UsageResult {
    let key = api_key.trim();
    if key.is_empty() {
        return UsageResult::message("Synthetic API key not available. Add a key to view usage.");
    }
    let reply = match usage_get(
        client,
        url,
        &[
            ("Authorization", format!("Bearer {key}")),
            ("Accept", "application/json".into()),
        ],
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => {
            return UsageResult::plan_message("Synthetic", format!("Synthetic error: {error}"));
        }
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::plan_message(
            "Synthetic",
            "Synthetic authentication failed. Check the API key.",
        );
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::plan_message(
            "Synthetic",
            format!("Synthetic quotas API error ({})", reply.status),
        );
    }
    let Some(data) = usage_json(&reply.body) else {
        return UsageResult::plan_message("Synthetic", "Synthetic quotas response was not JSON.");
    };
    let nested =
        |value: Option<&Value>, key: &str| -> Option<Obj> { value?.get(key)?.as_object().cloned() };
    let root = Value::Object(data.clone());
    let mut quotas = Obj::new();
    if let Some(row) =
        synthetic_count_row(nested(Some(&root), "subscription"), "Subscription requests")
    {
        quotas.insert("Requests".into(), row);
    }
    let search = root.get("search").cloned();
    if let Some(row) = synthetic_count_row(nested(search.as_ref(), "hourly"), "Search (hourly)") {
        quotas.insert("Search (hourly)".into(), row);
    }
    // The weekly pool publishes only the percentage still available.
    if let Some(row) = synthetic_weekly_row(nested(Some(&root), "planWeeklyLimit")) {
        quotas.insert("Weekly".into(), row);
    }
    if quotas.is_empty() {
        return UsageResult::plan_message(
            "Synthetic",
            "Synthetic connected. No quota data reported for this key.",
        );
    }
    UsageResult {
        plan: "Synthetic".into(),
        quotas,
        ..UsageResult::default()
    }
}

/// One absolute request bucket; a missing bucket or non-positive limit yields no row.
fn synthetic_count_row(bucket: Option<Obj>, name: &str) -> Option<Value> {
    let bucket = bucket?;
    let total = usage_num(bucket.get("limit"), 0.0);
    if total <= 0.0 {
        return None;
    }
    let used = usage_num(bucket.get("requests"), 0.0).max(0.0).min(total);
    let remaining_pct = ((total - used) / total * 100.0).round();
    Some(json!({
        "name": name, "used": jn(used), "total": jn(total), "remaining": jn(total - used),
        "percentage": jn((used / total * 100.0).round()),
        "colorPercentage": jn(remaining_pct), "percentageIsUsed": true,
        "remainingPercentage": jn(remaining_pct), "unlimited": false,
        "resetAt": usage_reset_time(bucket.get("renewsAt")),
    }))
}

/// `planWeeklyLimit` → 0-100 bar; no percentage means no weekly window.
fn synthetic_weekly_row(weekly: Option<Obj>) -> Option<Value> {
    let weekly = weekly?;
    let raw = weekly
        .get("percentRemaining")
        .filter(|v| !v.is_null() && v.as_str() != Some(""))?;
    let pct = usage_finite_num(Some(raw))?;
    let remaining = pct.clamp(0.0, 100.0);
    let used = ((100.0 - remaining) * 100.0).round() / 100.0;
    Some(json!({
        "name": "Weekly", "used": jn(used), "total": 100, "remaining": jn(remaining),
        "percentage": jn(used), "colorPercentage": jn(remaining.round()),
        "percentageIsUsed": true, "remainingPercentage": jn(remaining), "unlimited": false,
        "resetAt": usage_reset_time(weekly.get("nextRegenAt")),
    }))
}

#[cfg(test)]
mod tests;
