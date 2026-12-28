//! ZCode plan-lane usage: the start-plan grant buckets behind the two plan
//! models, plus the claimable campaign preview and the claim call.
//!
//! `GET /api/v1/zcode-plan/billing/balance` answers both the plan definitions
//! and the per-entitlement balances; `billing/current` is the definitions-only
//! fallback. The balance endpoint refuses any request without a `x-device-mid`
//! UUID (code 3001) and the `app_version`/`platform` query; `current` wants
//! bare auth only.

use std::collections::{BTreeMap, HashSet};

use reqwest::{Client, Method};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    Obj, UsageResult, usage_do, usage_get, usage_json, usage_num, usage_reset_time, usage_str,
};

pub(in crate::usage) const BALANCE_PATH: &str = "/api/v1/zcode-plan/billing/balance";
pub(in crate::usage) const CURRENT_PATH: &str = "/api/v1/zcode-plan/billing/current";
/// Plans this account may claim (the dashboard's claimable badge and chooser).
pub(in crate::usage) const PREVIEW_PATH: &str = "/api/v1/zcode-plan/billing/preview";
pub(in crate::usage) const CLAIM_PATH: &str = "/api/v1/zcode-plan/billing/claim";
/// The app version the plan endpoints are queried with; upstream refuses claims from stale clients.
const APP_VERSION: &str = "3.16.3";
pub(super) const DEFAULT_ORIGIN: &str = "https://zcode.z.ai";

/// One plan the account may claim right now.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(in crate::usage) struct ClaimablePlan {
    pub plan_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub priority: f64,
    pub total_tokens: f64,
    #[serde(skip_serializing_if = "is_zero")]
    pub allowance_day: f64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub period: String,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

/// Outcome of one claim, as the dashboard reads it.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::usage) struct ClaimResult {
    pub claimed: bool,
    pub plan_id: String,
    pub code: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
}

/// Billing GET failure carrying the HTTP status when there was one.
#[derive(Debug)]
pub(in crate::usage) struct BillingError {
    pub status: u16,
    pub message: String,
}

fn billing_headers(jwt: &str, device_mid: &str) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Authorization", format!("Bearer {jwt}")),
        ("Accept", "application/json".into()),
    ];
    if !device_mid.is_empty() {
        headers.push(("X-Device-Mid", device_mid.to_owned()));
    }
    headers
}

/// The billing device UUID: the stored deviceId, else a stable fallback in UUID
/// shape (the gateway parses it as one).
pub(super) fn device_mid(device_id: &str) -> String {
    let id = device_id.trim();
    if !id.is_empty() {
        return id.to_owned();
    }
    let sum = Sha256::digest(b"9router-zcode-billing");
    let be32 = |range: std::ops::Range<usize>| {
        u64::from_be_bytes({
            let mut buf = [0u8; 8];
            let slice = &sum[range.clone()];
            buf[8 - slice.len()..].copy_from_slice(slice);
            buf
        })
    };
    let lo = be32(8..16);
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        be32(0..4),
        be32(4..6),
        be32(6..8) & 0x0fff,
        ((lo >> 48) & 0x3fff) | 0x8000,
        lo & 0xffff_ffff_ffff
    )
}

/// One billing GET, unwrapping the `{code,msg,data}` envelope. A non-zero code
/// inside a 200 is an error carrying the envelope's own message.
async fn billing_get(
    client: &Client,
    origin: &str,
    path: &str,
    jwt: &str,
    device_mid: &str,
) -> Result<Obj, BillingError> {
    let reply = usage_get(
        client,
        &format!("{origin}{path}"),
        &billing_headers(jwt, device_mid),
    )
    .await
    .map_err(|error| BillingError {
        status: 0,
        message: error.message,
    })?;
    let status = reply.status;
    if !(200..300).contains(&status) {
        return Err(BillingError {
            status,
            message: format!("HTTP {status}"),
        });
    }
    let Some(env) = usage_json(&reply.body) else {
        return Err(BillingError {
            status,
            message: "response was not JSON".into(),
        });
    };
    let code = usage_num(env.get("code"), 0.0);
    if code != 0.0 {
        let msg = usage_str(env.get("msg"));
        let message = if msg.is_empty() {
            format!("code {}", code as i64)
        } else {
            msg.to_owned()
        };
        return Err(BillingError { status, message });
    }
    Ok(env
        .get("data")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default())
}

fn bare(message: impl Into<String>, plan: &str) -> UsageResult {
    UsageResult {
        plan: plan.into(),
        message: message.into(),
        bare: true,
        ..UsageResult::default()
    }
}

pub(super) async fn fetch_zcode_usage(
    client: &Client,
    origin: &str,
    jwt: &str,
    device_id: &str,
) -> UsageResult {
    let jwt = jwt.trim();
    if jwt.is_empty() {
        return bare("ZCode usage unavailable: no plan token stored", "");
    }
    let mid = device_mid(device_id);
    let path = format!("{BALANCE_PATH}?app_version={APP_VERSION}&platform=linux-amd64");
    let body = match billing_get(client, origin, &path, jwt, &mid).await {
        Ok(body) => body,
        // The auth answer is read before the generic error: a user with an
        // expired token must not be told to "retry".
        Err(error) if error.status == 401 || error.status == 403 => {
            return bare(
                "ZCode authentication expired. Please re-authorize this connection.",
                "ZCode",
            );
        }
        Err(error) => {
            return bare(
                format!("ZCode connected. Unable to fetch usage: {}", error.message),
                "",
            );
        }
    };
    let (mut plans, balances) = plan_rows(Some(&body));
    if plans.is_empty() {
        // Balance answered without plan definitions: current is the fallback (bare auth).
        if let Ok(current) = billing_get(client, origin, CURRENT_PATH, jwt, "").await {
            let (current_plans, _) = plan_rows(Some(&current));
            if !current_plans.is_empty() {
                plans = current_plans;
            }
        }
    }
    let quotas = quota_rows(&plans, &balances);
    // The preview is the ONLY place an unclaimed campaign appears, so it rides
    // along even when quotas is empty; its failure must not hide the rows.
    let claimable = claimable_plans(client, origin, jwt, device_id)
        .await
        .unwrap_or_default();
    let mut extra = Obj::new();
    if !claimable.is_empty() {
        extra.insert("claimable".into(), json!(claimable));
    }
    if quotas.is_empty() {
        return UsageResult {
            plan: "ZCode".into(),
            message: "ZCode connected. No plan grants reported for this account.".into(),
            bare: true,
            extra,
            ..UsageResult::default()
        };
    }
    UsageResult {
        plan: "ZCode".into(),
        quotas,
        extra,
        ..UsageResult::default()
    }
}

/// Drops the vendor prefix and title-cases an all-caps label ("ZCODE WEEKEND BUILD" → "Weekend Build").
pub(super) fn plan_label(name: &str) -> String {
    let mut name = name.trim();
    for prefix in ["ZCODE ", "ZCode "] {
        name = name.strip_prefix(prefix).unwrap_or(name);
    }
    if !name.is_empty() && name == name.to_uppercase() {
        return name
            .to_lowercase()
            .split_whitespace()
            .map(|word| {
                let mut chars = word.chars();
                chars
                    .next()
                    .map(|first| format!("{}{}", first.to_uppercase(), chars.as_str()))
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    name.to_owned()
}

/// Reads the claim preview and flattens it to the plans with a plan id; only
/// the first entitlement's figures show since the card needs one headline number.
pub(in crate::usage) async fn claimable_plans(
    client: &Client,
    origin: &str,
    jwt: &str,
    device_id: &str,
) -> Result<Vec<ClaimablePlan>, BillingError> {
    let path = format!("{PREVIEW_PATH}?app_version={APP_VERSION}&platform=linux-amd64");
    let body = billing_get(client, origin, &path, jwt, &device_mid(device_id)).await?;
    let mut out = Vec::new();
    for plan in body
        .get("plans")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        let id = usage_str(plan.get("plan_id")).trim();
        if id.is_empty() {
            continue;
        }
        let mut entry = ClaimablePlan {
            plan_id: id.to_owned(),
            name: plan_label(usage_str(plan.get("name"))),
            description: usage_str(plan.get("description")).trim().to_owned(),
            priority: usage_num(plan.get("priority"), 0.0),
            total_tokens: 0.0,
            allowance_day: 0.0,
            period: String::new(),
        };
        for ent in plan
            .get("entitlements")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
        {
            entry.total_tokens += usage_num(ent.get("grant_units"), 0.0);
            if entry.allowance_day == 0.0 {
                entry.allowance_day = usage_num(ent.get("allowance_day"), 0.0);
            }
            if entry.period.is_empty() {
                entry.period = usage_str(ent.get("period")).to_lowercase();
            }
        }
        if entry.name.is_empty() {
            entry.name = id.to_owned();
        }
        out.push(entry);
    }
    Ok(out)
}

/// Posts one claim and maps the envelope to a result. Terminal failure codes
/// 1001-1005 are reported verbatim with the server's own message, not retried.
pub(in crate::usage) async fn claim_plan(
    client: &Client,
    origin: &str,
    jwt: &str,
    device_id: &str,
    plan_id: &str,
) -> (ClaimResult, u16, Result<(), String>) {
    let mut res = ClaimResult {
        plan_id: plan_id.to_owned(),
        ..ClaimResult::default()
    };
    let plan_id = plan_id.trim();
    if plan_id.is_empty() {
        return (res, 400, Err("planId is required".into()));
    }
    let mut headers = vec![
        ("Authorization", format!("Bearer {jwt}")),
        ("Accept", "application/json".into()),
        ("Content-Type", "application/json".into()),
        ("X-ZCode-App-Version", APP_VERSION.into()),
        ("X-Platform", "linux-amd64".into()),
    ];
    let mid = device_mid(device_id);
    if !mid.is_empty() {
        headers.push(("X-Device-Mid", mid));
    }
    let payload = json!({"plan_id": plan_id}).to_string().into_bytes();
    let reply = match usage_do(
        client,
        Method::POST,
        &format!("{origin}{CLAIM_PATH}"),
        &headers,
        Some(payload),
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return (res, 0, Err(error.message)),
    };
    let status = reply.status;
    if status == 401 || status == 403 {
        return (
            res,
            status,
            Err("ZCode authentication expired. Please re-authorize this connection.".into()),
        );
    }
    let Some(env) = usage_json(&reply.body) else {
        return (res, status, Err(format!("HTTP {status}")));
    };
    res.code = usage_num(env.get("code"), -1.0) as i64;
    res.message = first_text(&[usage_str(env.get("msg")), usage_str(env.get("message"))]);
    if !(200..300).contains(&status) {
        if res.message.is_empty() {
            res.message = format!("HTTP {status}");
        }
        let message = res.message.clone();
        return (res, status, Err(message));
    }
    if res.code != 0 {
        if res.message.is_empty() {
            res.message = format!("code {}", res.code);
        }
        let message = res.message.clone();
        return (res, status, Err(message));
    }
    if env
        .get("data")
        .and_then(|d| d.get("plan"))
        .is_none_or(Value::is_null)
    {
        return (res, status, Err("claim answer carried no plan".into()));
    }
    res.claimed = true;
    (res, status, Ok(()))
}

fn first_text(values: &[&str]) -> String {
    values
        .iter()
        .map(|v| v.trim())
        .find(|v| !v.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Splits a balance/current payload into plan definitions and per-entitlement balance rows.
pub(super) fn plan_rows(data: Option<&Obj>) -> (Vec<Obj>, Vec<Obj>) {
    let rows = |key: &str| -> Vec<Obj> {
        data.and_then(|d| d.get(key))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|row| row.as_object().cloned())
            .collect()
    };
    (rows("plans"), rows("balances"))
}

/// Model ids an entitlement bills, from its `model:`-prefixed capabilities.
fn capability_models(row: &Obj) -> Vec<String> {
    row.get("capabilities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|cap| cap.strip_prefix("model:"))
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

struct Entitlement {
    plan_name: String,
    show_name: String,
    models: Vec<String>,
    grant_units: f64,
    period_end: f64,
}

struct Bucket {
    display: String,
    plan_name: String,
    model: String,
    total: f64,
    used: f64,
    /// Whatever unit upstream sent for period_end/ends_at; `usage_reset_time` normalises both.
    reset_epoch: f64,
}

/// Merges plan entitlements and balance rows into per-grant dashboard rows. Plan
/// grants differ in kind (a daily window resets, a one-time campaign dies with
/// the plan), so each bucket keeps its own plan name and reset.
pub(super) fn quota_rows(plans: &[Obj], balances: &[Obj]) -> Obj {
    let mut ents: BTreeMap<String, Entitlement> = BTreeMap::new();
    for plan in plans {
        let plan_name = match usage_str(plan.get("name")) {
            "" => usage_str(plan.get("plan_id")),
            name => name,
        };
        let ends_at = usage_num(plan.get("ends_at"), 0.0);
        for ent in plan
            .get("entitlements")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
        {
            let id = usage_str(ent.get("entitlement_id"));
            if id.is_empty() {
                continue;
            }
            ents.insert(
                id.to_owned(),
                Entitlement {
                    plan_name: plan_name.to_owned(),
                    show_name: usage_str(ent.get("show_name")).to_owned(),
                    models: capability_models(ent),
                    grant_units: usage_num(ent.get("grant_units"), 0.0),
                    period_end: ends_at,
                },
            );
        }
    }
    let mut buckets: Vec<(String, Bucket)> = Vec::new();
    let mut add = |key: String,
                   display: &str,
                   plan_name: &str,
                   model: &str,
                   total: f64,
                   used: f64,
                   period_end: f64| {
        let at = match buckets.iter().position(|(existing, _)| *existing == key) {
            Some(at) => at,
            None => {
                buckets.push((
                    key,
                    Bucket {
                        display: display.to_owned(),
                        plan_name: plan_name.to_owned(),
                        model: model.to_owned(),
                        total: 0.0,
                        used: 0.0,
                        reset_epoch: 0.0,
                    },
                ));
                buckets.len() - 1
            }
        };
        let bucket = &mut buckets[at].1;
        bucket.total += total;
        bucket.used += used;
        if period_end > bucket.reset_epoch {
            bucket.reset_epoch = period_end;
        }
    };
    let mut seen = HashSet::new();
    for balance in balances {
        let id = usage_str(balance.get("entitlement_id"));
        seen.insert(id.to_owned());
        let meta = ents.get(id);
        let total = usage_num(
            balance.get("total_units"),
            meta.map_or(0.0, |m| m.grant_units),
        );
        let used = usage_num(balance.get("used_units"), 0.0);
        let mut period_end = usage_num(balance.get("period_end"), 0.0);
        if period_end == 0.0 {
            period_end = meta.map_or(0.0, |m| m.period_end);
        }
        let plan_name = match meta.map_or("", |m| m.plan_name.as_str()) {
            "" => usage_str(balance.get("plan_id")),
            name => name,
        };
        let display = match usage_str(balance.get("show_name")) {
            "" => meta.map_or("", |m| m.show_name.as_str()),
            name => name,
        };
        let mut models = capability_models(balance);
        if models.is_empty() {
            models = meta.map(|m| m.models.clone()).unwrap_or_default();
        }
        if models.is_empty() {
            models = vec![display.to_lowercase()];
        }
        for model in models {
            // Key per model × entitlement: two grants billing one model stay two bars.
            add(
                format!("{model}|{id}"),
                display,
                plan_name,
                &model,
                total,
                used,
                period_end,
            );
        }
    }
    // Entitlements defined but absent from the usage list still show their grant.
    for (id, meta) in &ents {
        if seen.contains(id) {
            continue;
        }
        let models = if meta.models.is_empty() {
            vec![meta.show_name.to_lowercase()]
        } else {
            meta.models.clone()
        };
        for model in models {
            add(
                format!("{model}|{id}"),
                &meta.show_name,
                &meta.plan_name,
                &model,
                meta.grant_units,
                0.0,
                meta.period_end,
            );
        }
    }
    let mut quotas = Obj::new();
    for (_, bucket) in buckets {
        let name = if bucket.plan_name.is_empty() {
            bucket.display.clone()
        } else {
            format!("{} ({})", bucket.display, plan_label(&bucket.plan_name))
        };
        let mut key = name.clone();
        let mut i = 2;
        while quotas.contains_key(&key) {
            key = format!("{name} ({i})");
            i += 1;
        }
        // The generic row renderer reads `remaining` as the remaining PERCENT;
        // the raw token counts travel as used/total.
        let pct = if bucket.total > 0.0 {
            ((bucket.total - bucket.used) / bucket.total * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        quotas.insert(
            key,
            json!({
                "total": super::jn(bucket.total), "used": super::jn(bucket.used),
                "remaining": (pct + 0.5) as i64, "unit": "tokens",
                "resetAt": usage_reset_time(Some(&json!(bucket.reset_epoch))), "model": bucket.model,
            }),
        );
    }
    quotas
}

#[cfg(test)]
mod tests;
