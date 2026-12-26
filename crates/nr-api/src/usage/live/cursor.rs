//! Cursor IDE quota: DashboardService Connect JSON on api2.cursor.sh.
//!
//! Pro / Team / Ultra plans report spend buckets on GetCurrentPeriodUsage;
//! Enterprise request buckets come from the `/auth/usage` fallback; the plan
//! label is a best-effort GetPlanInfo read that fails open.

use base64::Engine as _;
use reqwest::{Client, Method};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::{Obj, UsageResult, jn, psd_str, usage_do, usage_json, usage_quota, usage_reset_time};

pub(in crate::usage) struct Urls {
    pub period: String,
    pub plan_info: String,
    pub auth_usage: String,
}

impl Default for Urls {
    fn default() -> Self {
        Self {
            period: "https://api2.cursor.sh/aiserver.v1.DashboardService/GetCurrentPeriodUsage"
                .into(),
            plan_info: "https://api2.cursor.sh/aiserver.v1.DashboardService/GetPlanInfo".into(),
            auth_usage: "https://api2.cursor.sh/auth/usage".into(),
        }
    }
}

const CLIENT_VERSION: &str = "3.12.17";
const CLIENT_COMMIT: &str = "0fb762053c34788bb7760d5673f8a6d4c8589d50";

/// Strips the `method::token` prefix the IDE stores in its vscdb.
pub(super) fn clean_token(access_token: &str) -> &str {
    access_token
        .split_once("::")
        .map_or(access_token, |(_, after)| after)
}

/// `sha256(input + salt)` as hex.
pub(super) fn hashed_64_hex(input: &str, salt: &str) -> String {
    hex::encode(Sha256::digest(format!("{input}{salt}").as_bytes()))
}

/// The IDE's Jyh cipher over a minute-stamp: six big-endian timestamp bytes,
/// each XORed with the rolling key and offset by its index, URL-safe base64
/// without padding, then the machine id.
pub(super) fn checksum_at(unix_minutes: i64, machine_id: &str) -> String {
    let ts = unix_minutes as u64;
    let mut bytes = [
        (ts >> 40) as u8,
        (ts >> 32) as u8,
        (ts >> 24) as u8,
        (ts >> 16) as u8,
        (ts >> 8) as u8,
        ts as u8,
    ];
    let mut key: u8 = 165;
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = (*byte ^ key).wrapping_add((i % 256) as u8);
        key = *byte;
    }
    format!(
        "{}{machine_id}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

fn checksum(machine_id: &str) -> String {
    checksum_at(
        chrono::Utc::now().timestamp_millis() / 1_000_000,
        machine_id,
    )
}

/// UUIDv5 in the DNS namespace.
fn uuid_v5_dns(name: &str) -> String {
    const DNS: [u8; 16] = [
        0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30,
        0xc8,
    ];
    let mut hasher = Sha1::new();
    hasher.update(DNS);
    hasher.update(name.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// The IDE identity headers: bearer token, the connection's machine id (or the
/// sha256 derivation the IDE falls back to), the uuidv5 session id, the sha256
/// client key and the Jyh-cipher checksum over that machine id.
pub(super) fn usage_headers(access_token: &str, machine_id: &str) -> Vec<(&'static str, String)> {
    let token = clean_token(access_token);
    let effective = if machine_id.is_empty() {
        hashed_64_hex(token, "machineId")
    } else {
        machine_id.to_owned()
    };
    let arch = if std::env::consts::ARCH == "aarch64" {
        "aarch64"
    } else {
        "x64"
    };
    let os = std::env::consts::OS;
    vec![
        ("authorization", format!("Bearer {token}")),
        ("connect-accept-encoding", "gzip".into()),
        ("connect-protocol-version", "1".into()),
        ("content-type", "application/connect+proto".into()),
        ("user-agent", "connect-es/1.6.1".into()),
        ("x-amzn-trace-id", format!("Root={}", uuid::Uuid::new_v4())),
        ("x-client-key", hashed_64_hex(token, "")),
        ("x-cursor-checksum", checksum(&effective)),
        ("x-cursor-client-version", CLIENT_VERSION.into()),
        ("x-cursor-client-commit", CLIENT_COMMIT.into()),
        ("x-cursor-client-type", "ide".into()),
        ("x-cursor-client-os", os.into()),
        ("x-cursor-client-arch", arch.into()),
        ("x-cursor-client-device-type", "desktop".into()),
        ("x-cursor-config-version", uuid::Uuid::new_v4().to_string()),
        ("x-cursor-timezone", "UTC".into()),
        ("x-ghost-mode", "true".into()),
        ("x-request-id", uuid::Uuid::new_v4().to_string()),
        ("x-session-id", uuid_v5_dns(token)),
    ]
}

/// The usage fetcher's own header set: the IDE identity, but as a JSON request.
pub(super) fn connect_json_headers(
    access_token: &str,
    machine_id: &str,
) -> Vec<(&'static str, String)> {
    let mut headers = usage_headers(access_token, machine_id);
    for (name, value) in [
        ("content-type", "application/json"),
        ("accept", "application/json"),
    ] {
        match headers.iter_mut().find(|(key, _)| *key == name) {
            Some(slot) => slot.1 = value.into(),
            None => headers.push((name, value.into())),
        }
    }
    headers
}

fn number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(0.0)
}

/// Integer cents to a 2-decimal USD figure.
fn cents_to_usd(cents: Option<&Value>) -> f64 {
    number(cents).round() / 100.0
}

fn remaining_from_percent(percent_used: Option<&Value>) -> f64 {
    (100.0 - number(percent_used).clamp(0.0, 100.0)).max(0.0)
}

fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|v| !v.is_null())
}

pub(super) async fn fetch_cursor_usage(
    client: &Client,
    urls: &Urls,
    access_token: &str,
    psd: &Obj,
) -> UsageResult {
    let mut plan = "Cursor".to_owned();
    let token = access_token.trim();
    if token.is_empty() {
        return UsageResult::plan_message(
            plan,
            "Cursor access token not available. Reconnect Cursor to view quota.",
        );
    }
    let machine_id = psd_str(psd, &["machineId"]);
    // The period payload is a Connect JSON POST with an empty body.
    let period = match usage_do(
        client,
        Method::POST,
        &urls.period,
        &connect_json_headers(token, &machine_id),
        Some(b"{}".to_vec()),
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return UsageResult::plan_message(plan, format!("Cursor error: {error}")),
    };
    if period.status == 401 || period.status == 403 {
        return UsageResult::plan_message(
            plan,
            "Cursor authentication failed. Reconnect the Cursor provider.",
        );
    }
    let mut quotas = Obj::new();
    let mut display_message = String::new();
    if period.status == 200
        && let Some(body) = usage_json(&period.body)
    {
        quotas = period_quotas(&body);
        display_message = body
            .get("displayMessage")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
    }
    if quotas.is_empty() {
        // Enterprise plans report nothing on the period payload; the request
        // buckets live on the plain REST endpoint.
        let headers = [
            ("Authorization", format!("Bearer {}", clean_token(token))),
            ("Accept", "application/json".into()),
        ];
        if let Ok(auth) = usage_do(client, Method::GET, &urls.auth_usage, &headers, None).await {
            if auth.status == 200 {
                if let Some(buckets) = usage_json(&auth.body) {
                    quotas = auth_usage_quotas(&buckets);
                }
            } else if period.status != 200 {
                return UsageResult::plan_message(
                    plan,
                    format!("Cursor usage API error ({})", period.status),
                );
            }
        }
    }
    if quotas.is_empty() {
        let message = if display_message.is_empty() {
            "Cursor connected. No quota data returned for this plan.".to_owned()
        } else {
            display_message
        };
        return UsageResult::plan_message(plan, message);
    }
    // The plan label is a best-effort third read; a failure keeps "Cursor".
    if let Ok(info) = usage_do(
        client,
        Method::POST,
        &urls.plan_info,
        &connect_json_headers(token, &machine_id),
        Some(b"{}".to_vec()),
    )
    .await
        && info.status == 200
        && let Some(doc) = usage_json(&info.body)
        && let Some(name) = doc.pointer_str("/planInfo/planName")
    {
        plan = format!("Cursor {name}");
    }
    UsageResult {
        plan,
        quotas,
        ..UsageResult::default()
    }
}

trait PointerStr {
    fn pointer_str(&self, path: &str) -> Option<String>;
}

impl PointerStr for Obj {
    fn pointer_str(&self, path: &str) -> Option<String> {
        super::pointer(self, path)
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }
}

/// Maps GetCurrentPeriodUsage onto the dashboard rows.
fn period_quotas(period: &Obj) -> Obj {
    let mut quotas = Obj::new();
    let reset_at = usage_reset_time(period.get("billingCycleEnd"));
    if let Some(plan_usage) = period.get("planUsage").and_then(Value::as_object) {
        let limit_cents = number(plan_usage.get("limit"));
        let mut used_cents = number(plan_usage.get("includedSpend"));
        if used_cents == 0.0 {
            used_cents = number(plan_usage.get("totalSpend"));
        }
        let percent = present(plan_usage.get("totalPercentUsed"));
        if limit_cents > 0.0 {
            let total = cents_to_usd(Some(&json!(limit_cents)));
            let mut remaining = cents_to_usd(plan_usage.get("remaining"));
            if remaining == 0.0 {
                remaining = cents_to_usd(Some(&json!((limit_cents - used_cents).max(0.0))));
            }
            let mut row = usage_quota(cents_to_usd(Some(&json!(used_cents))), total, &reset_at);
            if let Some(percent) = percent {
                row.insert(
                    "remainingPercentage".into(),
                    jn(remaining_from_percent(Some(percent))),
                );
            } else if total > 0.0 {
                row.insert(
                    "remainingPercentage".into(),
                    jn(remaining.max(0.0) / total * 100.0),
                );
            }
            quotas.insert("Plan (USD)".into(), Value::Object(row));
        } else if let Some(percent) = percent {
            let mut row = usage_quota(number(Some(percent)), 100.0, &reset_at);
            row.insert(
                "remainingPercentage".into(),
                jn(remaining_from_percent(Some(percent))),
            );
            quotas.insert("Included usage".into(), Value::Object(row));
        }
        for (key, label) in [
            ("autoPercentUsed", "Auto models (%)"),
            ("apiPercentUsed", "Named models (%)"),
        ] {
            if let Some(percent) = present(plan_usage.get(key)) {
                let used = number(Some(percent)).clamp(0.0, 100.0);
                let mut row = usage_quota(used, 100.0, &reset_at);
                row.insert(
                    "remainingPercentage".into(),
                    jn(remaining_from_percent(Some(percent))),
                );
                quotas.insert(label.into(), Value::Object(row));
            }
        }
    }
    if let Some(spend) = period.get("spendLimitUsage").and_then(Value::as_object) {
        let individual_limit = number(spend.get("individualLimit"));
        let pooled_limit = number(spend.get("pooledLimit"));
        let (label, limit, used_key, remaining_key) = if individual_limit > 0.0 {
            (
                "On-demand (USD)",
                individual_limit,
                "individualUsed",
                "individualRemaining",
            )
        } else if pooled_limit > 0.0 {
            (
                "Team on-demand (USD)",
                pooled_limit,
                "pooledUsed",
                "pooledRemaining",
            )
        } else {
            return quotas;
        };
        let mut remaining = cents_to_usd(spend.get(remaining_key));
        if remaining == 0.0 {
            remaining = cents_to_usd(Some(&json!((limit - number(spend.get(used_key))).max(0.0))));
        }
        let total = cents_to_usd(Some(&json!(limit)));
        let mut row = usage_quota(cents_to_usd(spend.get(used_key)), total, &reset_at);
        row.insert(
            "remainingPercentage".into(),
            jn(remaining.max(0.0) / total * 100.0),
        );
        quotas.insert(label.into(), Value::Object(row));
    }
    quotas
}

/// Every object bucket carrying a positive `maxRequestUsage` becomes a "<key> requests" row.
fn auth_usage_quotas(data: &Obj) -> Obj {
    let reset_at = usage_reset_time(data.get("startOfMonth"));
    let mut quotas = Obj::new();
    for (key, bucket) in data {
        let Some(bucket) = bucket.as_object() else {
            continue;
        };
        let total = number(bucket.get("maxRequestUsage"));
        if total <= 0.0 {
            continue;
        }
        quotas.insert(
            format!("{key} requests"),
            Value::Object(usage_quota(
                number(bucket.get("numRequests")),
                total,
                &reset_at,
            )),
        );
    }
    quotas
}

#[cfg(test)]
mod tests;
