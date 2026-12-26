//! ClinePass quota: percent-used windows from the plan usage-limits route.
//!
//! The route answers both a plain API key (`Bearer clp_…`) and the Cline OAuth
//! WorkOS JWT (`Bearer workos:<JWT>` plus the client identity headers). An API
//! key wins when both are present.

use std::collections::HashMap;

use reqwest::Client;
use serde_json::Value;

use super::{
    Obj, UsageResult, claude::window_row, pointer, snippet, usage_finite_num, usage_get, usage_json,
};

pub(super) const USAGE_URL: &str = "https://api.cline.bot/api/v1/users/me/plan/usage-limits";
const PLAN: &str = "ClinePass";
const WINDOWS: [(&str, &str); 3] = [
    ("five_hour", "Session (5h)"),
    ("weekly", "Weekly (7d)"),
    ("monthly", "Monthly"),
];

/// WorkOS JWTs ride a `workos:` prefix; clp_ API keys ride plain Bearer.
fn is_workos_jwt(token: &str) -> bool {
    if token.starts_with("workos:") || !token.starts_with("eyJ") {
        return false;
    }
    match token.find('.') {
        Some(dot) if dot > 3 => token[..dot]
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
        _ => false,
    }
}

pub(super) fn cline_auth_header(token: &str) -> String {
    let token = token.trim();
    if is_workos_jwt(token) {
        format!("workos:{token}")
    } else {
        token.to_owned()
    }
}

/// Mirrors upstream `buildAuthHeaders`; `None` when no credential is present.
fn usage_headers(access_token: &str, api_key: &str) -> Option<Vec<(&'static str, String)>> {
    let key = api_key.trim();
    if !key.is_empty() {
        return Some(vec![
            ("Accept", "application/json".into()),
            ("Authorization", format!("Bearer {key}")),
        ]);
    }
    let token = access_token.trim();
    if token.is_empty() {
        return None;
    }
    let version = env!("CARGO_PKG_VERSION");
    Some(vec![
        ("Accept", "application/json".into()),
        ("HTTP-Referer", "https://cline.bot".into()),
        ("X-Title", "Cline".into()),
        ("User-Agent", format!("9Router/{version}")),
        (
            "X-PLATFORM",
            std::env::consts::OS.replace("windows", "win32"),
        ),
        ("X-PLATFORM-VERSION", "v22.0.0".into()),
        ("X-CLIENT-TYPE", "9router".into()),
        ("X-CLIENT-VERSION", version.into()),
        ("X-CORE-VERSION", version.into()),
        ("X-IS-MULTIROOT", "false".into()),
        (
            "Authorization",
            format!("Bearer {}", cline_auth_header(token)),
        ),
    ])
}

pub(super) async fn fetch_clinepass_usage(
    client: &Client,
    url: &str,
    access_token: &str,
    api_key: &str,
) -> UsageResult {
    let Some(headers) = usage_headers(access_token, api_key) else {
        return UsageResult::message("ClinePass access token or API key not available.");
    };
    let reply = match usage_get(client, url, &headers).await {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("ClinePass usage error: {error}")),
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::plan_message(
            PLAN,
            "ClinePass authentication expired. Please re-authorize.",
        );
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::plan_message(
            PLAN,
            format!(
                "ClinePass usage API error ({}){}",
                reply.status,
                snippet(&reply.body)
            ),
        );
    }
    let Some(payload) = usage_json(&reply.body) else {
        return UsageResult::message("ClinePass usage response was not JSON.");
    };
    let mut by_type: HashMap<&str, &Obj> = HashMap::new();
    for limit in pointer(&payload, "/data/limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        if let Some(kind) = limit
            .get("type")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            by_type.insert(kind, limit);
        }
    }
    let mut quotas = Obj::new();
    for (kind, label) in WINDOWS {
        if let Some(limit) = by_type.get(kind) {
            let used = usage_finite_num(limit.get("percentUsed")).unwrap_or(0.0);
            if let Some(row) = window_row(Some(used), limit.get("resetsAt")) {
                quotas.insert(label.into(), row);
            }
        }
    }
    if quotas.is_empty() {
        return UsageResult::plan_message(
            PLAN,
            "ClinePass connected. No usage limits reported for this plan.",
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
