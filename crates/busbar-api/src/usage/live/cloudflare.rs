//! Cloudflare Workers AI has no quota API: today's neurons are read from the
//! GraphQL Analytics dataset and shown against the documented free allocation
//! (reset 00:00 UTC). The account id and date travel as variables, never in
//! the query text.

use chrono::{Datelike, Duration, Utc};
use reqwest::Client;
use serde_json::{Value, json};

use super::{Obj, UsageResult, jn, pointer, usage_num, usage_post, usage_str};

const FREE_DAILY_NEURONS: f64 = 10_000.0;

const QUERY: &str = "query WorkersAiDailyUsage($accountTag: string!, $since: Date!) {
  viewer {
    accounts(filter: { accountTag: $accountTag }) {
      aiInferenceAdaptiveGroups(filter: { date_geq: $since }, limit: 100) {
        count
        sum {
          totalNeurons
        }
      }
    }
  }
}";

pub(super) const PERMISSION_MESSAGE: &str =
    "Cloudflare API token lacks the Account Analytics: Read permission needed for neuron usage.";

pub(super) async fn fetch_cloudflare_ai_usage(
    client: &Client,
    url: &str,
    api_key: &str,
    psd: &Obj,
) -> UsageResult {
    let account_id = usage_str(psd.get("accountId")).trim();
    if account_id.is_empty() {
        return UsageResult::message(
            "Cloudflare Account ID missing. Add it to the connection to view usage.",
        );
    }
    let token = api_key.trim();
    if token.is_empty() {
        return UsageResult::message(
            "Cloudflare API token not available. Add a token to view usage.",
        );
    }
    let override_limit = usage_num(psd.get("dailyNeuronLimit"), 0.0);
    let limit = if override_limit > 0.0 {
        override_limit
    } else {
        FREE_DAILY_NEURONS
    };
    let today = Utc::now();
    let payload = json!({
        "query": QUERY,
        "variables": {"accountTag": account_id, "since": today.format("%Y-%m-%d").to_string()},
    });
    let (status, payload) = match usage_post(
        client,
        url,
        Some(&payload),
        &[
            ("Authorization", format!("Bearer {token}")),
            ("Content-Type", "application/json".into()),
        ],
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("Cloudflare usage error: {error}")),
    };
    if status == 401 || status == 403 {
        return UsageResult::message(PERMISSION_MESSAGE);
    }
    if !(200..300).contains(&status) {
        return UsageResult::message(format!("Cloudflare analytics API error ({status})"));
    }
    let Some(payload) = payload else {
        return UsageResult::message("Cloudflare analytics response was not JSON.");
    };
    if let Some(first) = payload
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|errors| errors.first())
    {
        let first = usage_str(first.get("message"));
        if is_auth_error(first) {
            return UsageResult::message(PERMISSION_MESSAGE);
        }
        let first = if first.is_empty() {
            "unknown error"
        } else {
            first
        };
        return UsageResult::message(format!("Cloudflare analytics query error: {first}"));
    }
    let groups = pointer(
        &payload,
        "/data/viewer/accounts/0/aiInferenceAdaptiveGroups",
    )
    .and_then(Value::as_array);
    let (mut neurons, mut requests) = (0.0_f64, 0.0_f64);
    for row in groups.into_iter().flatten() {
        let n = usage_num(row.pointer("/sum/totalNeurons"), 0.0);
        if n > 0.0 {
            neurons += n;
        }
        let c = usage_num(row.get("count"), 0.0);
        if c > 0.0 {
            requests += c;
        }
    }
    let tomorrow = today.date_naive() + Duration::days(1);
    let reset_at = format!(
        "{:04}-{:02}-{:02}T00:00:00Z",
        tomorrow.year(),
        tomorrow.month(),
        tomorrow.day()
    );
    let used = neurons.round();
    let remaining = (limit - used).max(0.0);
    let remaining_pct = if limit > 0.0 {
        ((remaining / limit * 100.0).clamp(0.0, 100.0) * 100.0).round() / 100.0
    } else {
        100.0
    };
    let mut quotas = Obj::new();
    // No absolute "remaining": the dashboard reads that field as a percentage.
    quotas.insert(
        "neurons".into(),
        json!({
            "name": "Neurons (daily)", "displayName": "Neurons (daily)",
            "used": jn(used), "total": jn(limit), "remainingPercentage": jn(remaining_pct),
            "resetAt": reset_at, "unlimited": false,
        }),
    );
    quotas.insert(
        "requests".into(),
        json!({
            "name": "Requests (today)", "displayName": "Requests (today)",
            "used": jn(requests.round()), "total": 0, "resetAt": reset_at, "unlimited": true,
            "limitUnknown": true,
        }),
    );
    let plan = if override_limit > 0.0 {
        format!("Workers AI ({} neurons/day)", format_neuron_limit(limit))
    } else {
        "Workers AI · best-effort (free tier 10k neurons/day)".into()
    };
    let mut extra = Obj::new();
    extra.insert("resetDate".into(), json!(reset_at));
    UsageResult {
        plan,
        quotas,
        extra,
        ..UsageResult::default()
    }
}

fn is_auth_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "not authorized",
        "not authorised",
        "unauthorized",
        "unauthorised",
        "permission",
        "forbidden",
        "authentication",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// `2000` → `2,000`.
fn format_neuron_limit(limit: f64) -> String {
    let digits = (limit.round() as i64).to_string();
    if digits.len() <= 3 {
        return digits;
    }
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests;
