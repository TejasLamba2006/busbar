//! Groq rate-limit headers and Command Code credits/subscriptions.

use std::sync::LazyLock;

use regex::Regex;
use reqwest::{Client, header::HeaderMap};
use serde_json::{Value, json};

use super::{
    Obj, UsageResult, first_non_empty, jn, pointer, snippet, usage_get, usage_json, usage_num,
    usage_quota, usage_reset_time,
};

/// Subscription tiers that carry no paid capacity.
pub(super) static FREE_TIER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(free|none|null)$").expect("free tier regex"));

static GROQ_DURATION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)(ms|s|m|h)").expect("groq duration regex"));

/// Milliseconds in a Groq reset header such as `2m59.56s`.
pub(super) fn parse_groq_duration_ms(value: &str) -> Option<i64> {
    let mut total = 0.0_f64;
    let mut matched = false;
    for caps in GROQ_DURATION_RE.captures_iter(value) {
        matched = true;
        let amount: f64 = caps[1].parse().unwrap_or(0.0);
        total += match &caps[2] {
            "h" => amount * 3_600_000.0,
            "m" => amount * 60_000.0,
            "ms" => amount,
            _ => amount * 1000.0,
        };
    }
    matched.then_some(total as i64)
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

fn groq_rate_limit_quota(
    headers: &HeaderMap,
    limit: &str,
    remaining: &str,
    reset: &str,
) -> Option<Value> {
    let (limit_raw, remaining_raw) = (header(headers, limit), header(headers, remaining));
    if limit_raw.is_empty() || remaining_raw.is_empty() {
        return None;
    }
    let limit: f64 = limit_raw
        .trim()
        .parse()
        .ok()
        .filter(|n: &f64| !n.is_nan())?;
    let remaining: f64 = remaining_raw
        .trim()
        .parse()
        .ok()
        .filter(|n: &f64| !n.is_nan())?;
    let reset_at = parse_groq_duration_ms(header(headers, reset))
        .map(|ms| {
            (chrono::Utc::now() + chrono::Duration::milliseconds(ms))
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string()
        })
        .unwrap_or_default();
    Some(Value::Object(usage_quota(
        limit - remaining,
        limit,
        &reset_at,
    )))
}

pub(super) async fn fetch_groq_usage(client: &Client, url: &str, api_key: &str) -> UsageResult {
    let key = api_key.trim();
    if key.is_empty() {
        return UsageResult::message("Groq API key not available. Add a key to view usage.");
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
        Err(error) => return UsageResult::message(format!("Groq error: {error}")),
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::plan_message("Groq", "Groq authentication failed. Check the API key.");
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::plan_message(
            "Groq",
            format!(
                "Groq usage API error ({}){}",
                reply.status,
                snippet(&reply.body)
            ),
        );
    }
    let requests = groq_rate_limit_quota(
        &reply.headers,
        "x-ratelimit-limit-requests",
        "x-ratelimit-remaining-requests",
        "x-ratelimit-reset-requests",
    );
    let tokens = groq_rate_limit_quota(
        &reply.headers,
        "x-ratelimit-limit-tokens",
        "x-ratelimit-remaining-tokens",
        "x-ratelimit-reset-tokens",
    );
    if requests.is_none() && tokens.is_none() {
        return UsageResult::plan_message(
            "Groq",
            "Groq connected. No rate-limit data reported for this key yet.",
        );
    }
    let mut quotas = Obj::new();
    if let Some(row) = requests {
        quotas.insert("Requests".into(), row);
    }
    if let Some(row) = tokens {
        quotas.insert("Tokens".into(), row);
    }
    UsageResult {
        plan: "Groq".into(),
        quotas,
        ..UsageResult::default()
    }
}

fn plan_name(plan_id: &str) -> Option<&'static str> {
    Some(match plan_id {
        "individual-go" | "individual-go-v1" => "Go",
        "individual-goat" => "GOAT",
        "individual-pro" | "individual-pro-v1" => "Pro",
        "individual-provider" => "Provider",
        "individual-max" => "Max",
        "individual-ultra" => "Ultra",
        "teams-pro" => "Teams Pro",
        _ => return None,
    })
}

fn plan_cap(plan_id: &str) -> f64 {
    match plan_id {
        "individual-go" | "individual-go-v1" => 10.0,
        "individual-goat" => 70.0,
        "individual-pro" => 30.0,
        "individual-pro-v1" => 80.0,
        "individual-provider" => 15.0,
        "individual-max" => 150.0,
        "individual-ultra" => 300.0,
        "teams-pro" => 40.0,
        _ => 0.0,
    }
}

/// Folds the API's bare tier ids ("go", "pro") onto full plan ids.
pub(super) fn normalize_plan_id(plan_id: &str) -> String {
    let normalized = plan_id.trim().to_lowercase();
    match normalized.as_str() {
        "go" => "individual-go",
        "go-v1" => "individual-go-v1",
        "goat" => "individual-goat",
        "pro" => "individual-pro",
        "provider" => "individual-provider",
        "max" => "individual-max",
        "ultra" => "individual-ultra",
        _ => return normalized,
    }
    .to_owned()
}

fn reset_or_null(value: Option<&Value>) -> Value {
    let reset = usage_reset_time(value);
    if reset.is_empty() {
        Value::Null
    } else {
        json!(reset)
    }
}

fn command_code_window(window: Option<&Value>) -> Option<Obj> {
    let window = window?.as_object()?;
    let used = usage_num(window.get("used"), 0.0);
    let total = usage_num(window.get("cap"), 0.0);
    if total <= 0.0 && used <= 0.0 {
        return None;
    }
    let (total, used) = (total.max(0.0), used.max(0.0));
    let (percentage, color) = if total > 0.0 {
        (
            (used / total * 100.0).round(),
            ((total - used) / total * 100.0).round(),
        )
    } else {
        (0.0, 100.0)
    };
    let reset = reset_or_null(window.get("resetAt"));
    // A window with no usage and no reset is idle, not unknown.
    let empty = if used == 0.0 && reset.is_null() {
        json!("No usage in this window")
    } else {
        Value::Null
    };
    let mut row = Obj::new();
    for (key, value) in [
        ("used", jn(used)),
        ("total", jn(total)),
        ("remaining", jn((total - used).max(0.0))),
        ("percentage", jn(percentage)),
        ("colorPercentage", jn(color)),
        ("percentageIsUsed", json!(true)),
        ("unlimited", json!(false)),
        ("resetAt", reset),
        ("emptyMessage", empty),
    ] {
        row.insert(key.into(), value);
    }
    Some(row)
}

pub(super) async fn fetch_command_code_usage(
    client: &Client,
    api_base: &str,
    api_key: &str,
) -> UsageResult {
    let key = api_key.trim();
    if key.is_empty() {
        return UsageResult::message(
            "Command Code API key not available. Add a key to view usage.",
        );
    }
    let base = api_base.strip_suffix('/').unwrap_or(api_base);
    let headers = [
        ("Authorization", format!("Bearer {key}")),
        ("Accept", "application/json".into()),
    ];
    let auth_err = || {
        UsageResult::plan_message(
            "Command Code",
            "Command Code authentication failed. Check the API key.",
        )
    };
    let whoami = match usage_get(client, &format!("{base}/alpha/whoami?limits=1"), &headers).await {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("Command Code error: {error}")),
    };
    if whoami.status == 401 || whoami.status == 403 {
        return auth_err();
    }
    if !(200..300).contains(&whoami.status) {
        return UsageResult::plan_message(
            "Command Code",
            format!("Command Code usage API error ({})", whoami.status),
        );
    }
    let org_id = usage_json(&whoami.body)
        .and_then(|body| {
            pointer(&body, "/org/id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let query = if org_id.is_empty() {
        String::new()
    } else {
        format!(
            "?orgId={}",
            url::form_urlencoded::byte_serialize(org_id.as_bytes()).collect::<String>()
        )
    };
    let credits_url = format!("{base}/alpha/billing/credits{query}");
    let subs_url = format!("{base}/alpha/billing/subscriptions{query}");
    let (credits, subs) = tokio::join!(
        usage_get(client, &credits_url, &headers),
        usage_get(client, &subs_url, &headers),
    );
    let (credits, subs) = match (credits, subs) {
        (Ok(credits), Ok(subs)) => (credits, subs),
        (Err(error), _) | (_, Err(error)) => {
            return UsageResult::message(format!("Command Code error: {error}"));
        }
    };
    if [credits.status, subs.status]
        .iter()
        .any(|s| *s == 401 || *s == 403)
    {
        return auth_err();
    }
    if !(200..300).contains(&credits.status) {
        return UsageResult::plan_message(
            "Command Code",
            format!("Command Code credits API error ({})", credits.status),
        );
    }
    if !(200..300).contains(&subs.status) {
        return UsageResult::plan_message(
            "Command Code",
            format!("Command Code subscriptions API error ({})", subs.status),
        );
    }
    let credits_body = usage_json(&credits.body).unwrap_or_default();
    let subs_body = usage_json(&subs.body).unwrap_or_default();
    let sub_data = subs_body.get("data").and_then(Value::as_object);
    let raw_plan_id = sub_data
        .and_then(|d| d.get("planId"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let plan_id = normalize_plan_id(raw_plan_id);
    let plan = plan_name(&plan_id).map_or_else(
        || first_non_empty(&[raw_plan_id, "Command Code"]).to_owned(),
        str::to_owned,
    );
    let cap = plan_cap(&plan_id);
    let wallet = credits_body.get("credits").and_then(Value::as_object);
    let amount = |key: &str| usage_num(wallet.and_then(|w| w.get(key)), 0.0);
    let remaining = amount("monthlyCredits") + amount("purchasedCredits") + amount("freeCredits");
    let (used, total) = if cap > 0.0 {
        ((cap - remaining).max(0.0), cap)
    } else {
        (0.0, remaining)
    };
    let (pct, color) = if cap > 0.0 {
        (
            (used / cap * 100.0).round(),
            (remaining / cap * 100.0).round(),
        )
    } else {
        (0.0, 100.0)
    };
    let mut quotas = Obj::new();
    quotas.insert(
        "Credits".into(),
        json!({
            "name": "Monthly", "used": jn(used), "total": jn(total), "remaining": jn(remaining),
            "percentage": jn(pct), "colorPercentage": jn(color), "percentageIsUsed": true,
            "unlimited": cap <= 0.0,
            "resetAt": reset_or_null(sub_data.and_then(|d| d.get("currentPeriodEnd"))),
        }),
    );
    let windows = credits_body.get("windowLimits").and_then(Value::as_object);
    for (source, label, name) in [
        ("fiveHour", "Session (5h)", "5-hour limit"),
        ("weekly", "Weekly", "Weekly limit"),
    ] {
        if let Some(mut row) = command_code_window(windows.and_then(|w| w.get(source))) {
            row.insert("name".into(), json!(name));
            quotas.insert(label.into(), Value::Object(row));
        }
    }
    UsageResult {
        plan,
        quotas,
        ..UsageResult::default()
    }
}

#[cfg(test)]
mod tests;
