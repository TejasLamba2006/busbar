//! OpenCode Zen quota: percent consumed per billing period, normalized to a
//! 0..100 used/total pair.

use reqwest::Client;
use serde_json::{Value, json};

use super::{Obj, UsageResult, jn, usage_finite_num, usage_get, usage_json, usage_reset_time};

pub(super) const USAGE_URL: &str = "https://opencode.ai/zen/v1/usage";
const PLAN: &str = "OpenCode Zen";
const PERIODS: [(&str, &str); 3] = [
    ("rolling", "Rolling"),
    ("weekly", "Weekly"),
    ("monthly", "Monthly"),
];

/// Maps `.../zen/v1/chat/completions` to `.../zen/v1/usage`; empty when no
/// known endpoint suffix is present.
pub(super) fn usage_url_from_base(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    for suffix in ["/chat/completions", "/responses", "/messages"] {
        if let Some(trimmed) = base.strip_suffix(suffix) {
            return format!("{trimmed}/usage");
        }
    }
    String::new()
}

pub(super) async fn fetch_opencode_zen_usage(
    client: &Client,
    default_url: &str,
    api_key: &str,
    base_url: &str,
) -> UsageResult {
    let key = api_key.trim();
    if key.is_empty() {
        return UsageResult::message(
            "OpenCode Zen API key not available. Add a key to view usage.",
        );
    }
    let derived = usage_url_from_base(base_url);
    let url = if derived.is_empty() {
        default_url
    } else {
        &derived
    };
    let reply = match usage_get(
        client,
        url,
        &[
            ("Authorization", format!("Bearer {key}")),
            ("Accept", "application/json".into()),
            ("User-Agent", super::USAGE_USER_AGENT.into()),
        ],
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("OpenCode Zen error: {error}")),
    };
    match reply.status {
        401 => {
            return UsageResult::plan_message(
                PLAN,
                "OpenCode Zen authentication failed. Check the API key.",
            );
        }
        403 => {
            let entitlement = usage_json(&reply.body)
                .and_then(|body| {
                    body.get("error")?
                        .get("type")?
                        .as_str()
                        .map(|t| t == "EntitlementError")
                })
                .unwrap_or(false);
            return UsageResult::plan_message(
                PLAN,
                if entitlement {
                    "OpenCode Zen billing required for this API key."
                } else {
                    "OpenCode Zen access forbidden for this API key."
                },
            );
        }
        status if !(200..300).contains(&status) => {
            return UsageResult::plan_message(
                PLAN,
                format!("OpenCode Zen usage API error ({status})."),
            );
        }
        _ => {}
    }
    let body = usage_json(&reply.body);
    let Some(usage) = body
        .as_ref()
        .and_then(|b| b.get("usage"))
        .and_then(Value::as_object)
    else {
        return UsageResult::plan_message(
            PLAN,
            "OpenCode Zen usage response did not contain quota data.",
        );
    };
    let mut quotas = Obj::new();
    for (period, name) in PERIODS {
        let Some(quota) = usage.get(period).and_then(Value::as_object) else {
            continue;
        };
        let Some(percent) = usage_finite_num(quota.get("percent")) else {
            continue;
        };
        let used = percent.clamp(0.0, 100.0);
        quotas.insert(
            name.into(),
            json!({
                "used": jn(used), "total": 100, "remaining": jn(100.0 - used),
                "remainingPercentage": jn(100.0 - used),
                "resetAt": usage_reset_time(quota.get("resetsAt")), "unlimited": false,
            }),
        );
    }
    if quotas.is_empty() {
        return UsageResult::plan_message(
            PLAN,
            "OpenCode Zen usage response did not contain valid quota data.",
        );
    }
    UsageResult {
        plan: PLAN.into(),
        quotas,
        ..UsageResult::default()
    }
}

#[cfg(test)]
mod tests;
