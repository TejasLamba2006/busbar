//! free-pi quota: `GET {origin}/me/stats`. free-pi reports credits, not a
//! dollar budget, so credits and tokens are mapped and cost is left out.

use reqwest::Client;
use serde_json::{Value, json};

use super::{Obj, UsageResult, usage_get};

const ORIGIN: &str = busbar_providers::free_pi::ORIGIN;

/// Maps `.../v1/chat/completions` to `.../me/stats`.
pub(super) fn stats_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    for suffix in ["/v1/chat/completions", "/chat/completions", "/v1"] {
        if let Some(trimmed) = base.strip_suffix(suffix) {
            return format!("{trimmed}/me/stats");
        }
    }
    if base.is_empty() {
        return format!("{ORIGIN}/me/stats");
    }
    format!("{base}/me/stats")
}

pub(super) async fn fetch_free_pi_usage(
    client: &Client,
    api_key: &str,
    base_url: &str,
) -> UsageResult {
    if api_key.is_empty() {
        return UsageResult::message("free-pi: no credential on this connection");
    }
    let reply = match usage_get(
        client,
        &stats_url(base_url),
        &[
            ("Authorization", format!("Bearer {api_key}")),
            ("Accept", "application/json".into()),
            ("User-Agent", busbar_providers::free_pi::USER_AGENT.into()),
        ],
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("free-pi: {error}")),
    };
    if reply.status == 401 {
        // Long-lived JWT with no refresh path: the same terminal state the executor reports.
        return UsageResult::message("free-pi: credential expired — sign in again");
    }
    if reply.status != 200 {
        return UsageResult::message(format!("free-pi: HTTP {}", reply.status));
    }
    let stats = match serde_json::from_slice::<Value>(&reply.body) {
        Ok(stats @ Value::Object(_)) => stats,
        Ok(_) => return UsageResult::message("free-pi: parse response: expected a JSON object"),
        Err(error) => return UsageResult::message(format!("free-pi: parse response: {error}")),
    };
    let int = |pointer: &str| stats.pointer(pointer).and_then(Value::as_i64);
    let text = |pointer: &str| {
        stats
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let tier = text("/tier");
    let refill_at = text("/refill_at");

    let mut quotas = Obj::new();
    if let (Some(remaining), Some(total)) =
        (int("/remaining_credits_today"), int("/allowance_credits"))
    {
        let mut daily =
            json!({"used": (total - remaining).max(0), "total": total, "unit": "credits"});
        if !refill_at.is_empty() {
            daily["resetsAt"] = json!(refill_at);
            // The name the Quota Tracker page reads.
            daily["resetAt"] = json!(refill_at);
        }
        quotas.insert("daily".into(), daily);
    }
    if let Some(credits) = int("/credit_credits") {
        quotas.insert(
            "purchased".into(),
            json!({"remaining": credits, "unit": "credits", "total": credits, "isCreditBalance": true, "currency": "credits"}),
        );
    }
    // A slow lane explains a latency change the user would otherwise blame on us.
    if text("/lane") == "fallback" {
        quotas.insert(
            "lane".into(),
            json!({"current": "fallback", "note": "upstream is serving this account on the slow lane"}),
        );
    }
    let mut extra = Obj::new();
    if let (Some(prompt), Some(completion)) =
        (int("/prompt_tokens_today"), int("/completion_tokens_today"))
    {
        extra.insert(
            "tokensToday".into(),
            json!({"prompt": prompt, "completion": completion}),
        );
    }
    if let (Some(prompt), Some(completion)) = (
        int("/lifetime/prompt_tokens"),
        int("/lifetime/completion_tokens"),
    ) {
        extra.insert(
            "lifetimeTokens".into(),
            json!({"prompt": prompt, "completion": completion}),
        );
    }
    if !refill_at.is_empty() {
        extra.insert("refillAt".into(), json!(refill_at));
    }
    UsageResult {
        plan: if tier.is_empty() {
            "free".into()
        } else {
            tier.into()
        },
        quotas,
        extra,
        ..UsageResult::default()
    }
}

#[cfg(test)]
mod tests;
