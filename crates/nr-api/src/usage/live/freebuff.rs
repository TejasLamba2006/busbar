//! Freebuff (codebuff) freebucks and session status.

use reqwest::Client;
use serde_json::{Value, json};

use super::{Obj, UsageResult, jn, usage_get, usage_num};

/// Session-status endpoint derived from a connection's base URL.
pub(super) fn session_status_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    for suffix in ["/v1/chat/completions", "/chat/completions", "/v1"] {
        if let Some(trimmed) = base.strip_suffix(suffix) {
            return format!("{trimmed}/api/v1/freebuff/session");
        }
    }
    if base.is_empty() {
        return "https://www.codebuff.com/api/v1/freebuff/session".into();
    }
    format!("{base}/api/v1/freebuff/session")
}

pub(super) async fn fetch_freebuff_usage(
    client: &Client,
    token: &str,
    base_url: &str,
) -> UsageResult {
    fetch_freebuff_usage_at(client, token, &session_status_url(base_url)).await
}

pub(super) async fn fetch_freebuff_usage_at(
    client: &Client,
    token: &str,
    url: &str,
) -> UsageResult {
    if token.is_empty() {
        return UsageResult::message("freebuff: no credential on this connection");
    }
    let reply = match usage_get(
        client,
        url,
        &[
            ("Authorization", format!("Bearer {token}")),
            ("User-Agent", "Freebuff-CLI/0.2.36".into()),
            ("Accept", "application/json".into()),
        ],
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("freebuff: {error}")),
    };
    if reply.status == 401 {
        return UsageResult::message("freebuff: credential expired — sign in again");
    }
    if reply.status != 200 {
        return UsageResult::message(format!("freebuff: HTTP {}", reply.status));
    }
    let status = match serde_json::from_slice::<Value>(&reply.body) {
        Ok(status @ Value::Object(_)) => status,
        Ok(_) => return UsageResult::message("freebuff: parse response: expected a JSON object"),
        Err(error) => return UsageResult::message(format!("freebuff: parse response: {error}")),
    };
    let text = |pointer: &str| {
        status
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let number = |pointer: &str| usage_num(status.pointer(pointer), 0.0);
    let mut quotas = Obj::new();
    let limit = number("/freebucks/daily/limit");
    if limit > 0.0 {
        quotas.insert(
            "daily".into(),
            json!({
                "used": jn(number("/freebucks/daily/spent")), "total": jn(limit),
                "remaining": jn(number("/freebucks/daily/remaining")),
                "displayName": "Daily Freebucks", "currency": "Freebucks",
                "resetAt": text("/freebucks/daily/resetAt"), "recurring": true,
            }),
        );
    }
    let balance = number("/freebucks/wallet/balance");
    if balance > 0.0 {
        quotas.insert(
            "wallet".into(),
            json!({
                "remaining": jn(balance), "displayName": "Wallet Balance",
                "isCreditBalance": true, "currency": "Freebucks",
            }),
        );
    }
    if text("/status") == "active" && !text("/expiresAt").is_empty() {
        let model = if text("/currentModel").is_empty() {
            "active"
        } else {
            text("/currentModel")
        };
        quotas.insert(
            "active_session".into(),
            json!({
                "used": 1, "total": 1,
                "displayName": format!("Active Session ({model})"),
                "resetAt": text("/expiresAt"),
            }),
        );
    }
    let plan = if text("/tier").is_empty() {
        "free"
    } else {
        text("/tier")
    };
    UsageResult {
        plan: plan.into(),
        quotas,
        ..UsageResult::default()
    }
}

#[cfg(test)]
mod tests;
