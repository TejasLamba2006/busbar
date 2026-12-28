//! grok-cli quota: billing + user profile (Go `usage_grokcli.go`).

use base64::Engine;
use reqwest::Client;
use serde_json::{Value, json};

use super::groq_commandcode::FREE_TIER_RE;
use super::{
    Obj, UsageResult, jn, psd_str, usage_finite_num, usage_get, usage_json, usage_quota,
    usage_reset_time,
};

const VERSION: &str = "1.0.44";
const USER_AGENT: &str = "grok-shell/1.0.44 (linux; x86_64)";

pub(in crate::usage) struct Urls {
    pub billing: String,
    pub user: String,
}

impl Default for Urls {
    fn default() -> Self {
        Self {
            billing: "https://cli-chat-proxy.grok.com/v1/billing?format=credits".into(),
            user: "https://cli-chat-proxy.grok.com/v1/user?include=subscription".into(),
        }
    }
}

fn headers(access_token: &str, psd: &Obj) -> Vec<(&'static str, String)> {
    let mut out = vec![
        ("Authorization", format!("Bearer {access_token}")),
        ("Accept", "application/json".to_owned()),
        ("User-Agent", USER_AGENT.to_owned()),
        ("x-xai-token-auth", "xai-grok-cli".to_owned()),
        ("x-grok-client-identifier", "grok-shell".to_owned()),
        ("x-grok-client-version", VERSION.to_owned()),
        ("x-grok-client-mode", "headless".to_owned()),
    ];
    let email = psd_str(psd, &["email"]);
    if !email.is_empty() {
        out.push(("x-email", email));
    }
    let user_id = psd_str(psd, &["userId", "principalId"]);
    if !user_id.is_empty() {
        out.push(("x-userid", user_id));
    }
    out
}

/// total <= 0 renders as an unlimited row with total 0 (the dashboard reads that as unlimited).
pub(super) fn grok_make_quota(used: f64, total: f64, reset_at: &str) -> Obj {
    if total <= 0.0 {
        let mut row = Obj::new();
        row.insert("used".into(), jn(used.max(0.0)));
        row.insert("total".into(), json!(0));
        row.insert("remainingPercentage".into(), json!(100));
        row.insert("resetAt".into(), Value::Null);
        row.insert("unlimited".into(), json!(true));
        return row;
    }
    usage_quota(used, total, reset_at)
}

fn text<'a>(object: &'a Obj, key: &str) -> &'a str {
    object
        .get(key)
        .and_then(Value::as_str)
        .map_or("", str::trim)
}

fn subscription_tier(user: &Obj, config: &Obj) -> String {
    for (index, object) in [user, config].into_iter().enumerate() {
        for key in ["subscriptionTier", "subscription_tier", "tier"] {
            if key == "tier" && index == 1 {
                continue;
            }
            if !text(object, key).is_empty() {
                return text(object, key).to_owned();
            }
        }
        if let Some(tier) = object
            .get("subscription")
            .and_then(Value::as_object)
            .map(|sub| text(sub, "tier"))
            .filter(|tier| !tier.is_empty())
        {
            return tier.to_owned();
        }
    }
    String::new()
}

fn resolve_plan(user: &Obj, config: &Obj) -> String {
    let tier = subscription_tier(user, config);
    if tier.is_empty() {
        return if user.get("hasGrokCodeAccess") == Some(&Value::Bool(true)) {
            "Grok Code"
        } else {
            "Grok Build"
        }
        .into();
    }
    tier.replace(['_', '-'], " ")
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn plan_from_token(access_token: &str) -> String {
    let Some(payload) = access_token.split('.').nth(1) else {
        return String::new();
    };
    let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload) else {
        return String::new();
    };
    let Ok(claims) = serde_json::from_slice::<Value>(&bytes) else {
        return String::new();
    };
    let tier = claims
        .get("tier")
        .and_then(Value::as_f64)
        .map(|tier| tier as i64);
    match tier {
        Some(0) => "Free",
        Some(1) => "SuperGrok",
        Some(2) => "X Basic",
        Some(3) => "X Premium",
        Some(4) => "X Premium Plus",
        Some(5) => "SuperGrok Heavy",
        Some(6) => "SuperGrok Lite",
        _ => "",
    }
    .into()
}

/// First value that is present and not JSON null (Go `firstNonEmptyAny`).
fn first_any<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    values
        .iter()
        .copied()
        .flatten()
        .find(|value| !value.is_null())
}

fn num(values: &[Option<&Value>]) -> Option<f64> {
    usage_finite_num(first_any(values))
}

fn nested<'a>(object: &'a Obj, key: &str) -> Option<&'a Obj> {
    object.get(key).and_then(Value::as_object)
}

pub(super) fn sub_access_of(billing: &Obj, user: &Obj) -> bool {
    let mut tier = subscription_tier(user, billing);
    if tier.is_empty()
        && let Some(config) = nested(billing, "config")
    {
        tier = subscription_tier(user, config);
    }
    !tier.is_empty() && !FREE_TIER_RE.is_match(&tier)
}

fn row(used: f64, total: f64, remaining_pct: f64, reset: Option<&str>) -> Value {
    json!({"used": jn(used), "total": jn(total), "remainingPercentage": jn(remaining_pct), "resetAt": reset.filter(|r| !r.is_empty()), "unlimited": false})
}

fn parse_billing(billing: &Obj, user: &Obj) -> (Obj, Obj) {
    let config = nested(billing, "config").unwrap_or(billing);
    let empty = Obj::new();
    let current_period_end = nested(config, "currentPeriod").unwrap_or(&empty).get("end");
    let reset = |value: Option<&Value>| usage_reset_time(value);
    let period_end = [
        config.get("billingPeriodEnd"),
        config.get("billing_period_end"),
        current_period_end,
        config.get("resetAt"),
        config.get("resetsAt"),
        config.get("periodEnd"),
        billing.get("billingPeriodEnd"),
        billing.get("billing_period_end"),
        billing.get("resetAt"),
        billing.get("resetsAt"),
        billing.get("periodEnd"),
    ]
    .into_iter()
    .map(reset)
    .find(|value| !value.is_empty())
    .unwrap_or_default();
    let mut quotas = Obj::new();
    let tier = subscription_tier(user, config);
    let sub_access = !tier.is_empty() && !FREE_TIER_RE.is_match(&tier);
    let both = |key: &str, snake: Option<&str>| -> Vec<Option<&Value>> {
        let mut values = vec![config.get(key)];
        values.extend(snake.map(|snake| config.get(snake)));
        values.push(billing.get(key));
        values.extend(snake.map(|snake| billing.get(snake)));
        values
    };

    let monthly_limit = num(&both("monthlyLimit", Some("monthly_limit")));
    let included_used = num(&both("includedUsed", Some("included_used")));
    let total_used = num(&both("totalUsed", Some("total_used")));
    if let Some(limit) = monthly_limit.filter(|limit| *limit > 0.0) {
        let used = included_used.or(total_used).unwrap_or(0.0);
        quotas.insert(
            "Monthly included".into(),
            Value::Object(grok_make_quota(used, limit, &period_end)),
        );
    }
    let on_demand_cap = num(&both("onDemandCap", None));
    let on_demand_used = num(&both("onDemandUsed", None));
    if let Some(cap) = on_demand_cap.filter(|cap| *cap > 0.0) {
        let used = on_demand_used.map_or(0.0, |used| used.max(0.0));
        quotas.insert(
            "On-demand".into(),
            Value::Object(grok_make_quota(used, cap, &period_end)),
        );
    } else if !sub_access && on_demand_cap == Some(0.0) && on_demand_used.is_some() {
        quotas.insert("On-demand".into(), row(1.0, 1.0, 0.0, Some(&period_end)));
    }
    if let Some(prepaid) = num(&both("prepaidBalance", None)).filter(|prepaid| *prepaid > 0.0) {
        quotas.insert("Prepaid".into(), row(0.0, prepaid, 100.0, None));
    }
    if let Some(pct) = num(&[
        config.get("creditUsagePercent"),
        config.get("credit_usage_percent"),
        billing.get("creditUsagePercent"),
    ])
    .filter(|pct| *pct >= 0.0)
    {
        quotas.insert(
            "Weekly SuperGrok".into(),
            Value::Object(grok_make_quota(pct.clamp(0.0, 100.0), 100.0, &period_end)),
        );
    }
    let bags = [
        nested(billing, "credits"),
        nested(billing, "creditBalance"),
        nested(billing, "usage"),
        nested(config, "credits"),
        nested(config, "includedCredits"),
        nested(config, "subscriptionCredits"),
    ];
    for bag in bags.into_iter().flatten().filter(|bag| !bag.is_empty()) {
        let total = num(&[
            bag.get("total"),
            bag.get("limit"),
            bag.get("cap"),
            bag.get("allocation"),
            bag.get("amount"),
        ]);
        let used = num(&[bag.get("used"), bag.get("spent"), bag.get("consumed")]);
        let remaining = num(&[bag.get("remaining"), bag.get("balance"), bag.get("left")]);
        if let Some(total) = total.filter(|total| *total > 0.0) {
            let resolved = used
                .or_else(|| remaining.map(|remaining| (total - remaining).max(0.0)))
                .unwrap_or(0.0);
            if !quotas.contains_key("Credits") {
                let reset_at = usage_reset_time(first_any(&[
                    bag.get("resetAt"),
                    bag.get("resetsAt"),
                    bag.get("end"),
                ]));
                let reset_at = if reset_at.is_empty() {
                    period_end.clone()
                } else {
                    reset_at
                };
                quotas.insert(
                    "Credits".into(),
                    Value::Object(grok_make_quota(resolved, total, &reset_at)),
                );
            }
        } else if let Some(remaining) = remaining.filter(|remaining| *remaining >= 0.0)
            && !quotas.contains_key("Credits")
        {
            let (total, pct) = if remaining <= 0.0 {
                (1.0, 0.0)
            } else {
                (remaining, 100.0)
            };
            quotas.insert("Credits".into(), row(0.0, total, pct, Some(&period_end)));
        }
    }
    (quotas, config.clone())
}

pub(super) async fn fetch_grok_cli_usage(
    client: &Client,
    urls: &Urls,
    access_token: &str,
    psd: &Obj,
) -> UsageResult {
    if access_token.trim().is_empty() {
        return UsageResult::message("Grok CLI access token not available.");
    }
    let headers = headers(access_token, psd);
    let (billing_res, user_res) = tokio::join!(
        usage_get(client, &urls.billing, &headers),
        usage_get(client, &urls.user, &headers)
    );
    let billing_res = match billing_res {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("Grok CLI error: {error}")),
    };
    if billing_res.status == 401 || billing_res.status == 403 {
        return UsageResult::message("Grok CLI authentication expired. Please re-authorize.");
    }
    if !(200..300).contains(&billing_res.status) {
        let mut message = format!("Grok CLI billing API error ({})", billing_res.status);
        let body = String::from_utf8_lossy(&billing_res.body);
        let body = body.trim();
        if !body.is_empty() {
            let mut end = body.len().min(200);
            while !body.is_char_boundary(end) {
                end -= 1;
            }
            message.push_str(&format!(": {}", &body[..end]));
        }
        return UsageResult::message(message);
    }
    let Some(billing) = usage_json(&billing_res.body) else {
        return UsageResult::message("Grok CLI billing response was not JSON.");
    };
    let user = user_res
        .ok()
        .filter(|reply| (200..300).contains(&reply.status))
        .and_then(|reply| usage_json(&reply.body))
        .unwrap_or_default();
    let (quotas, config) = parse_billing(&billing, &user);
    let mut plan = plan_from_token(access_token);
    if plan.is_empty() {
        plan = resolve_plan(&user, &config);
    }
    if quotas.is_empty() {
        let message = if sub_access_of(&billing, &user) {
            "Subscription access is active; Grok does not expose a numeric included quota."
        } else {
            "Grok Build connected, but no credit allotment was returned. Free promo may be exhausted."
        };
        return UsageResult::plan_message(plan, message);
    }
    UsageResult {
        plan,
        quotas,
        ..UsageResult::default()
    }
}

#[cfg(test)]
mod tests;
