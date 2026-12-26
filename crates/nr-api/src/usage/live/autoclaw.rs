//! AutoClaw credits: the overseas identity gateway's asset wallets, read the
//! way the desktop client reads its Credits panel.
//!
//! `GET /agent-assetmgr/api/v2/wallets` answers per-bucket balances
//! (daily / reward / subscription / fuel_pack / other) and
//! `GET /agent-assetmgr/api/v1/wallet-instances` breaks the buckets down by
//! scope with effective dates. Both need the managed MD5 sign envelope and a
//! bearer. Balances are credits, not a spend window, so every row is rendered
//! as a credit balance and a 0 balance is still a row.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use md5::{Digest, Md5};
use reqwest::Client;
use serde_json::{Value, json};

use super::{Obj, UsageResult, jn, usage_get, usage_num, usage_quota, usage_str};

const APP_ID: &str = "100003";
pub(super) const APP_KEY: &str = "38d2391985e2369a5fb8227d8e6cd5e5";
const WALLETS_PATH: &str = "/agent-assetmgr/api/v2/wallets?biz_app_id=autoclaw";
const INSTANCES_PATH: &str =
    "/agent-assetmgr/api/v1/wallet-instances?wallet_type=all&wallet_scope=all";
const LEDGERS_PATH: &str =
    "/agent-assetmgr/api/v1/ledgers_std?asset_type=point&wallet_type=all&page_size=50";
pub(super) const DEFAULT_ORIGIN: &str = "https://autoglm-api.autoglm.ai";

struct Wallet {
    kind: String,
    name: String,
    balance: f64,
    display: bool,
    priority: i64,
}

struct Instance {
    balance: f64,
    display: bool,
    effective: String,
}

/// Splits the stored `refresh_token|device_id|app_key` apiKey triple.
pub(super) fn split_credential(cred: &str) -> (String, String, String) {
    let mut parts = cred
        .trim()
        .splitn(3, '|')
        .map(|part| part.trim().to_owned());
    let refresh = parts.next().unwrap_or_default();
    (
        refresh,
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    )
}

fn sign(ts: &str, app_key: &str) -> String {
    hex::encode(Md5::digest(format!("{APP_ID}&{ts}&{app_key}").as_bytes()))
}

fn bearer(token: &str) -> String {
    if token.trim().starts_with("Bearer ") {
        token.to_owned()
    } else {
        format!("Bearer {token}")
    }
}

fn headers(access_token: &str, app_key: &str) -> Vec<(&'static str, String)> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
        .to_string();
    let app_key = if app_key.trim().is_empty() {
        APP_KEY
    } else {
        app_key
    };
    vec![
        ("Accept", "application/json".into()),
        (
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36".into(),
        ),
        ("X-Auth-Appid", APP_ID.into()),
        ("X-Auth-Sign", sign(&ts, app_key)),
        ("X-Auth-TimeStamp", ts),
        ("X-Product", "autoclaw".into()),
        ("X-Version", "2.6.1".into()),
        ("X-Tm", "win".into()),
        ("X-Lang", "zh-CN".into()),
        ("Authorization", bearer(access_token)),
    ]
}

pub(super) async fn fetch_autoclaw_usage(
    client: &Client,
    origin: &str,
    access_token: &str,
    _device_id: &str,
    app_key: &str,
) -> UsageResult {
    let access_token = access_token.trim();
    if access_token.is_empty() {
        return bare(UsageResult::message(
            "AutoClaw usage unavailable: no access token stored. Sign in again.",
        ));
    }
    let app_key = if app_key.trim().is_empty() {
        APP_KEY
    } else {
        app_key
    };
    let headers = headers(access_token, app_key);

    let reply = match usage_get(client, &format!("{origin}{WALLETS_PATH}"), &headers).await {
        Ok(reply) => reply,
        Err(error) => {
            return bare(UsageResult::message(format!(
                "AutoClaw connected. Unable to fetch credits: {error}"
            )));
        }
    };
    if matches!(reply.status, 401 | 403) {
        return bare(UsageResult::plan_message(
            "AutoClaw",
            "AutoClaw authentication expired. Please re-authorize this connection.",
        ));
    }
    if !(200..300).contains(&reply.status) {
        return bare(UsageResult::message(format!(
            "AutoClaw connected. Credits read failed (HTTP {}).",
            reply.status
        )));
    }
    let wallets = wallet_rows(&reply.body);
    let no_wallets = || {
        bare(UsageResult::plan_message(
            "AutoClaw",
            "AutoClaw connected. No credit wallets reported for this account.",
        ))
    };
    if wallets.is_empty() {
        return no_wallets();
    }

    // Instances enrich the wallet rows with scope + effective date; a failure
    // leaves the wallet balances standing on their own.
    let instances = match usage_get(client, &format!("{origin}{INSTANCES_PATH}"), &headers).await {
        Ok(reply) if (200..300).contains(&reply.status) => instance_rows(&reply.body),
        _ => BTreeMap::new(),
    };
    let day = if instances.contains_key("campaign") {
        day_label(client, origin, &headers).await
    } else {
        String::new()
    };

    let quotas = quota_rows(&wallets, &instances, &day);
    if quotas.is_empty() {
        return no_wallets();
    }
    let plan = if day.is_empty() {
        "AutoClaw".to_owned()
    } else {
        format!("AutoClaw ({day})")
    };
    let mut extra = Obj::new();
    extra.insert("campaignDay".into(), json!(day));
    extra.insert(
        "wallets".into(),
        Value::Array(
            wallets
                .iter()
                .map(|wallet| {
                    json!({
                        "public_wallet_type": wallet.kind,
                        "display_name": wallet.name,
                        "balance": jn(wallet.balance),
                        "display": wallet.display,
                        "priority": wallet.priority,
                    })
                })
                .collect(),
        ),
    );
    UsageResult {
        plan,
        quotas,
        extra,
        ..UsageResult::default()
    }
}

fn bare(mut result: UsageResult) -> UsageResult {
    result.bare = true;
    result
}

/// The `{code:0,data:{…}}` envelope's `data` object; anything else is `None`.
fn envelope_data(body: &[u8]) -> Option<Obj> {
    let Value::Object(mut env) = serde_json::from_slice::<Value>(body).ok()? else {
        return None;
    };
    if env.get("code").and_then(Value::as_i64).unwrap_or(0) != 0 {
        return None;
    }
    match env.remove("data") {
        Some(Value::Object(data)) => Some(data),
        _ => Some(Obj::new()),
    }
}

fn wallet_rows(body: &[u8]) -> Vec<Wallet> {
    let Some(data) = envelope_data(body) else {
        return Vec::new();
    };
    data.get("wallets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let kind = usage_str(row.get("public_wallet_type")).to_owned();
            (!kind.trim().is_empty()).then(|| Wallet {
                kind,
                name: usage_str(row.get("display_name")).to_owned(),
                balance: usage_num(row.get("balance"), 0.0),
                display: row.get("display").and_then(Value::as_bool).unwrap_or(false),
                priority: row.get("priority").and_then(Value::as_i64).unwrap_or(0),
            })
        })
        .collect()
}

fn instance_rows(body: &[u8]) -> BTreeMap<String, Instance> {
    let Some(data) = envelope_data(body) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for row in data
        .get("wallet_instances")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let scope = usage_str(row.get("wallet_scope")).to_lowercase();
        let mut scope = scope
            .strip_prefix("wallet_scope_")
            .unwrap_or(&scope)
            .trim()
            .to_owned();
        if scope.is_empty() {
            scope = usage_str(row.get("public_wallet_type"))
                .to_lowercase()
                .trim()
                .to_owned();
        }
        if scope.is_empty() {
            continue;
        }
        out.insert(
            scope,
            Instance {
                balance: usage_num(row.get("balance"), 0.0),
                display: row.get("display").and_then(Value::as_bool).unwrap_or(false),
                effective: usage_str(row.get("effective_at")).to_owned(),
            },
        );
    }
    out
}

/// Campaign day (`Day 4/7`) from the newest ledger credit; the ledger is
/// newest-first, so the first credit whose description matches wins.
async fn day_label(client: &Client, origin: &str, headers: &[(&str, String)]) -> String {
    let Ok(reply) = usage_get(client, &format!("{origin}{LEDGERS_PATH}"), headers).await else {
        return String::new();
    };
    if !(200..300).contains(&reply.status) {
        return String::new();
    }
    let Some(data) = envelope_data(&reply.body) else {
        return String::new();
    };
    for entry in data
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if usage_num(entry.get("amount"), 0.0) <= 0.0 {
            continue;
        }
        if let Some(day) = new_user_day(usage_str(entry.get("description"))) {
            return format!("Day {day}/7");
        }
    }
    String::new()
}

/// Digits `N` of the first `Day N/7` in `text`.
fn new_user_day(text: &str) -> Option<&str> {
    text.match_indices("Day ").find_map(|(at, marker)| {
        let rest = &text[at + marker.len()..];
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        (digits > 0 && rest[digits..].starts_with("/7")).then(|| &rest[..digits])
    })
}

fn credit_row(balance: f64, reset_at: &str, display: bool) -> Value {
    let mut row = usage_quota(0.0, balance, reset_at);
    row.insert("isCreditBalance".into(), json!(true));
    row.insert("currency".into(), json!("credits"));
    row.insert("unit".into(), json!("credits"));
    row.insert("remaining".into(), jn(balance));
    row.insert("display".into(), json!(display));
    Value::Object(row)
}

/// One credit-balance row per wallet bucket. A bucket with an instance row
/// borrows its effective date as `resetAt`; `display:false` buckets still
/// render so a drained daily grant does not vanish.
fn quota_rows(wallets: &[Wallet], instances: &BTreeMap<String, Instance>, day: &str) -> Obj {
    let mut quotas = Obj::new();
    for wallet in wallets {
        let reset_at = instances
            .get(&instance_key(&wallet.kind))
            .map_or("", |instance| instance.effective.as_str());
        quotas.insert(
            wallet_label(wallet),
            credit_row(wallet.balance, reset_at, wallet.display),
        );
    }
    if quotas.is_empty() {
        for (scope, instance) in instances {
            quotas.insert(
                instance_label(scope, day),
                credit_row(instance.balance, &instance.effective, instance.display),
            );
        }
    }
    quotas
}

fn wallet_label(wallet: &Wallet) -> String {
    match wallet.kind.to_lowercase().as_str() {
        "daily" => "Daily Points".into(),
        "reward" => "Reward Points".into(),
        "subscription" => "Subscription Points".into(),
        "fuel_pack" => "Fuel Pack Points".into(),
        "other" => "Other Points".into(),
        _ if !wallet.name.trim().is_empty() => wallet.name.clone(),
        _ => wallet.kind.clone(),
    }
}

fn instance_key(public_type: &str) -> String {
    match public_type.to_lowercase().as_str() {
        "reward" | "earned" => "campaign".into(),
        "subscription" => "monthly".into(),
        other => other.to_owned(),
    }
}

fn instance_label(scope: &str, day: &str) -> String {
    match scope {
        "daily" => "Daily Points".into(),
        "campaign" if day.is_empty() => "Campaign Points".into(),
        "campaign" => format!("Campaign Points ({day})"),
        "long_term" | "annual" => "Long-term Points".into(),
        "monthly" => "Monthly Points".into(),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests;
