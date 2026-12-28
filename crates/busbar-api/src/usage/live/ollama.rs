//! Ollama Cloud: `GET /api/usage` limits, `POST /api/me` plan and signup date,
//! `GET /api/balance` for accounts on the newer quota API.

use chrono::{DateTime, Datelike, TimeZone, Timelike, Utc};
use reqwest::{Client, Method};
use serde_json::{Value, json};

use super::{Obj, UsageResult, jn, usage_do, usage_get, usage_json, usage_str};

pub(in crate::usage) struct OllamaUrls {
    pub usage: String,
    pub me: String,
    pub balance: String,
}

impl Default for OllamaUrls {
    fn default() -> Self {
        Self {
            usage: "https://ollama.com/api/usage".into(),
            me: "https://ollama.com/api/me".into(),
            balance: "https://ollama.com/api/balance".into(),
        }
    }
}

/// Mirrors upstream OLLAMA_LIMIT_WINDOWS. `monthly` is the only window a free
/// account reports, so it must stay.
pub(super) const LIMIT_WINDOWS: [(&str, &str); 3] = [
    ("session", "Session (5h)"),
    ("weekly", "Weekly (7d)"),
    ("monthly", "Monthly"),
];

/// `usage` is a 0..1 ratio; no absolute `remaining` since the UI reads remainingPercentage.
pub(super) fn ratio_quota(ratio: f64, reset_at: &str) -> Value {
    let used = (ratio.clamp(0.0, 1.0) * 100.0).round();
    json!({
        "used": jn(used), "total": 100, "remainingPercentage": jn(100.0 - used),
        "resetAt": if reset_at.is_empty() { Value::Null } else { json!(reset_at) },
        "unlimited": false,
    })
}

/// Usage resets monthly from signup (ollama.com/pricing); empty on a bad date.
pub(super) fn next_monthly_reset_from_signup(created_at: &str, now: DateTime<Utc>) -> String {
    let Ok(anchor) = DateTime::parse_from_rfc3339(created_at) else {
        return String::new();
    };
    let anchor = anchor.with_timezone(&Utc);
    let elapsed = (now.year() - anchor.year()) * 12 + now.month() as i32 - anchor.month() as i32;
    for i in elapsed.max(0)..=elapsed + 1 {
        if let Some(candidate) = add_utc_months(anchor, i)
            && candidate > now
        {
            return candidate.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        }
    }
    String::new()
}

/// Clamps the day to the target month's length (Jan 31 + 1 month is Feb 28/29).
fn add_utc_months(t: DateTime<Utc>, months: i32) -> Option<DateTime<Utc>> {
    let total = t.month0() as i32 + months;
    let year = t.year() + total.div_euclid(12);
    let month = total.rem_euclid(12) as u32 + 1;
    let next_first = if month == 12 {
        chrono::NaiveDate::from_ymd_opt(year + 1, 1, 1)?
    } else {
        chrono::NaiveDate::from_ymd_opt(year, month + 1, 1)?
    };
    let last_day = next_first.pred_opt()?.day();
    Utc.with_ymd_and_hms(
        year,
        month,
        t.day().min(last_day),
        t.hour(),
        t.minute(),
        t.second(),
    )
    .single()
}

/// Finite number from a JSON number or numeric string (no `{val}` envelope).
fn num_ok(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|n| n.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

pub(super) async fn fetch_ollama_usage(
    client: &Client,
    urls: &OllamaUrls,
    api_key: &str,
) -> UsageResult {
    let key = api_key.trim();
    if key.is_empty() {
        return UsageResult::message("Ollama Cloud API key not available.");
    }
    let headers = [
        ("Authorization", format!("Bearer {key}")),
        ("Accept", "application/json".into()),
    ];
    let reply = match usage_get(client, &urls.usage, &headers).await {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("Ollama Cloud error: {error}")),
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::message("Ollama Cloud API key invalid or expired.");
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::message(format!("Ollama Cloud usage API error ({}).", reply.status));
    }
    let Some(data) = usage_json(&reply.body) else {
        return UsageResult::message("Ollama Cloud usage response was not JSON.");
    };
    let mut plan = "Ollama Cloud".to_owned();
    // /api/me carries the raw plan name and signup date: the only source for
    // the monthly row's reset, since Ollama exposes no reset timestamp.
    let (mut plan_raw, mut created_at) = (String::new(), String::new());
    if let Ok(me) = usage_do(client, Method::POST, &urls.me, &headers, None).await
        && (200..300).contains(&me.status)
        && let Some(me) = usage_json(&me.body)
    {
        plan_raw = usage_str(me.get("Plan")).trim().to_owned();
        created_at = usage_str(me.get("CreatedAt")).to_owned();
        let mut chars = plan_raw.chars();
        if let Some(first) = chars.next() {
            plan = format!("{}{}", first.to_uppercase(), chars.as_str().to_lowercase());
        }
    }
    let monthly_reset = if plan_raw.eq_ignore_ascii_case("free") && !created_at.is_empty() {
        next_monthly_reset_from_signup(&created_at, Utc::now())
    } else {
        String::new()
    };
    let limits = data.get("limits").and_then(Value::as_object);
    let mut quotas = Obj::new();
    for (key_name, label) in LIMIT_WINDOWS {
        let Some(entry) = limits
            .and_then(|l| l.get(key_name))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let Some(ratio) = entry
            .get("usage")
            .filter(|v| !v.is_null())
            .and_then(|v| num_ok(Some(v)))
        else {
            continue;
        };
        let reset = if key_name == "monthly" {
            monthly_reset.as_str()
        } else {
            ""
        };
        quotas.insert(label.into(), ratio_quota(ratio, reset));
    }
    // Accounts on the new API report nothing from the limits map above.
    if quotas.is_empty() {
        balance_quotas(client, &urls.balance, &headers, &mut quotas).await;
    }
    if quotas.is_empty() {
        return UsageResult::empty(
            plan,
            "Ollama Cloud did not report quota data for this connection.",
        );
    }
    UsageResult {
        plan,
        quotas,
        ..UsageResult::default()
    }
}

/// Best-effort `/api/balance`: a missing or malformed balance leaves the table empty.
async fn balance_quotas(client: &Client, url: &str, headers: &[(&str, String)], quotas: &mut Obj) {
    let Ok(reply) = usage_get(client, url, headers).await else {
        return;
    };
    if !(200..300).contains(&reply.status) {
        return;
    }
    let Some(balance) = usage_json(&reply.body) else {
        return;
    };
    let included = balance.get("included").and_then(Value::as_object);
    if let Some(included) = included {
        for (key, label) in [("session", "Session (5h)"), ("weekly", "Weekly (7d)")] {
            let Some(entry) = included.get(key).and_then(Value::as_object) else {
                continue;
            };
            // A missing remaining_percent reads as untouched, not exhausted.
            let remaining =
                num_ok(entry.get("remaining_percent")).map_or(100.0, |v| v.clamp(0.0, 100.0));
            let reset = usage_str(entry.get("resets_at"));
            quotas.insert(
                label.into(),
                json!({
                    "used": jn(((100.0 - remaining) * 100.0).round() / 100.0), "total": 100,
                    "remainingPercentage": jn(remaining),
                    "resetAt": if reset.is_empty() { Value::Null } else { json!(reset) },
                    "unlimited": false,
                }),
            );
        }
        if included.contains_key("allowance_usd") && included.contains_key("balance_usd") {
            let allowance = num_ok(included.get("allowance_usd")).unwrap_or(0.0);
            let balance_usd = num_ok(included.get("balance_usd")).unwrap_or(0.0);
            let remaining_pct = if allowance > 0.0 {
                (balance_usd / allowance * 10000.0).round() / 100.0
            } else {
                0.0
            };
            let until = usage_str(included.get("period").and_then(|p| p.get("until")));
            quotas.insert(
                "Allowance ($)".into(),
                json!({
                    "used": jn((((allowance - balance_usd) * 100.0).round() / 100.0).max(0.0)),
                    "total": jn(allowance), "remainingPercentage": jn(remaining_pct),
                    "resetAt": if until.is_empty() { Value::Null } else { json!(until) },
                    "unlimited": false, "unit": "USD",
                }),
            );
        }
    }
    if let Some(v) = balance
        .get("purchased")
        .and_then(Value::as_object)
        .and_then(|p| num_ok(p.get("balance_usd")))
        .filter(|v| *v > 0.0)
    {
        quotas.insert(
            "Purchased Credits".into(),
            json!({"used": 0, "total": jn(v), "remainingPercentage": 100, "isCreditBalance": true, "currency": "$"}),
        );
    }
}

#[cfg(test)]
mod tests;
