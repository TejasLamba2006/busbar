//! GLM Coding Plan quota (international + China) and the international
//! reset-card inventory/redeem flow.

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone, Utc};
use reqwest::Client;
use serde_json::{Value, json};

use super::{Obj, UsageResult, jn, usage_get, usage_json, usage_num};

pub(in crate::usage) struct GlmUrls {
    pub quota_international: String,
    pub quota_china: String,
    /// International only: glm-cn has no reset-card path.
    pub reset_list: String,
    pub reset_use: String,
}

impl Default for GlmUrls {
    fn default() -> Self {
        Self {
            quota_international: "https://api.z.ai/api/monitor/usage/quota/limit".into(),
            quota_china: "https://open.bigmodel.cn/api/monitor/usage/quota/limit".into(),
            reset_list: "https://api.z.ai/api/biz/customer-package-reset/list".into(),
            reset_use: "https://api.z.ai/api/biz/customer-package-reset/use".into(),
        }
    }
}

pub(super) async fn fetch_glm_usage(
    client: &Client,
    urls: &GlmUrls,
    provider: &str,
    token: &str,
) -> UsageResult {
    let token = token.trim();
    if token.is_empty() {
        return UsageResult::message("GLM API key not available.");
    }
    let url = if provider == "glm-cn" {
        &urls.quota_china
    } else {
        &urls.quota_international
    };
    let reply = match usage_get(client, url, &bearer_headers(token)).await {
        Ok(reply) => reply,
        Err(error) => return UsageResult::message(format!("GLM error: {error}")),
    };
    if reply.status == 401 {
        return UsageResult::message("GLM API key invalid or expired.");
    }
    if reply.status != 200 {
        return UsageResult::message(format!("GLM quota API error ({}).", reply.status));
    }
    let mut res = parse_glm_quota_response(usage_json(&reply.body).as_ref());
    // International accounts carry reset cards; attach them so the UI can list them.
    if provider == "glm"
        && let Ok(cards) = fetch_glm_reset_cards(client, &urls.reset_list, token).await
    {
        res.extra.insert("resetCards".into(), cards);
    }
    res
}

fn bearer_headers(token: &str) -> [(&'static str, String); 2] {
    [
        ("Authorization", format!("Bearer {}", token.trim())),
        ("Accept", "application/json".into()),
    ]
}

/// `{availableCount, cards}`; errors carry the text the handler maps to a status.
pub(in crate::usage) async fn fetch_glm_reset_cards(
    client: &Client,
    list_url: &str,
    token: &str,
) -> Result<Value, String> {
    let reply = usage_get(
        client,
        &format!("{list_url}?targetType=PERSONAL"),
        &bearer_headers(token),
    )
    .await?;
    if reply.status == 401 {
        return Err("GLM reset cards: unauthorized".into());
    }
    if reply.status != 200 {
        return Err(format!("GLM reset cards API error ({})", reply.status));
    }
    parse_glm_reset_cards_response(usage_json(&reply.body).as_ref())
}

/// Buckets `fiveHourResets` and `weekResets` are merged; only available cards
/// with a recordId and a future expiry are kept, sorted by expiry ascending.
pub(super) fn parse_glm_reset_cards_response(payload: Option<&Obj>) -> Result<Value, String> {
    let payload = payload.ok_or("GLM reset cards: nil response")?;
    // Z.ai wraps the buckets inside payload["data"].
    let data = payload
        .get("data")
        .and_then(Value::as_object)
        .unwrap_or(payload);
    let now = Utc::now();
    let mut cards: Vec<(String, Value)> = Vec::new();
    for (key, card_type) in [("fiveHourResets", "FIVE_HOUR"), ("weekResets", "WEEK")] {
        for item in data
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
        {
            if item.get("available") != Some(&Value::Bool(true)) {
                continue;
            }
            let record_id = match item.get("recordId") {
                Some(Value::String(id)) => id.trim().to_owned(),
                Some(Value::Number(n)) => n
                    .as_i64()
                    .map(|i| i.to_string())
                    .or_else(|| n.as_u64().map(|u| u.to_string()))
                    .unwrap_or_else(|| n.as_f64().map(|f| f.to_string()).unwrap_or_default()),
                _ => String::new(),
            };
            if record_id.is_empty() {
                continue;
            }
            let Some((expires_at, expires)) = parse_reset_expire_time(item.get("expireTime"))
            else {
                continue;
            };
            if now >= expires {
                continue;
            }
            cards.push((
                expires_at.clone(),
                json!({"recordId": record_id, "type": card_type, "expiresAt": expires_at}),
            ));
        }
    }
    cards.sort_by(|a, b| a.0.cmp(&b.0));
    let cards: Vec<Value> = cards.into_iter().map(|(_, card)| card).collect();
    Ok(json!({"availableCount": cards.len(), "cards": cards}))
}

/// ISO8601 with zone, or Beijing (UTC+08:00) naive datetimes; returns the UTC
/// RFC3339 string and instant.
pub(super) fn parse_reset_expire_time(value: Option<&Value>) -> Option<(String, DateTime<Utc>)> {
    let text = value?.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    let utc = if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        time.with_timezone(&Utc)
    } else {
        let beijing = FixedOffset::east_opt(8 * 3600)?;
        let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S")
            .ok()
            .or_else(|| {
                NaiveDate::parse_from_str(text, "%Y-%m-%d")
                    .ok()?
                    .and_hms_opt(0, 0, 0)
            })?;
        beijing
            .from_local_datetime(&naive)
            .single()?
            .with_timezone(&Utc)
    };
    Some((utc.format("%Y-%m-%dT%H:%M:%SZ").to_string(), utc))
}

/// RFC3339 with the shortest fractional-second form (Go `RFC3339Nano`).
fn rfc3339_nano(ms: i64) -> Option<String> {
    let time = DateTime::from_timestamp_millis(ms)?;
    let base = time.format("%Y-%m-%dT%H:%M:%S").to_string();
    let frac = format!("{:03}", ms.rem_euclid(1000));
    let frac = frac.trim_end_matches('0');
    Some(if frac.is_empty() {
        format!("{base}Z")
    } else {
        format!("{base}.{frac}Z")
    })
}

pub(super) fn parse_glm_quota_response(payload: Option<&Obj>) -> UsageResult {
    let data = payload
        .and_then(|p| p.get("data"))
        .and_then(Value::as_object);
    let mut quotas = Obj::new();
    for limit in data
        .and_then(|d| d.get("limits"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        let kind = limit
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind != "TOKENS_LIMIT" && kind != "CREDIT_LIMIT" {
            continue;
        }
        let used = usage_num(limit.get("percentage"), 0.0);
        let reset_ms = usage_num(limit.get("nextResetTime"), 0.0);
        let remaining = (100.0 - used).max(0.0);
        let unit = usage_num(limit.get("unit"), 0.0) as i64;
        let number = usage_num(limit.get("number"), 0.0) as i64;
        let key = if unit == 3 {
            format!("Session ({number}h)")
        } else if unit == 6 {
            "Weekly (7d)".to_owned()
        } else if kind == "TOKENS_LIMIT" {
            "Tokens".to_owned()
        } else {
            format!("Limit ({number})")
        };
        let reset_at = if reset_ms > 0.0 {
            rfc3339_nano(reset_ms as i64).map_or(Value::Null, Value::String)
        } else {
            Value::Null
        };
        quotas.insert(
            key,
            json!({
                "used": jn(used), "total": 100, "remaining": jn(remaining),
                "remainingPercentage": jn(remaining), "resetAt": reset_at, "unlimited": false,
            }),
        );
    }
    let level = data
        .and_then(|d| d.get("level"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut chars = level.chars();
    let plan = match chars.next() {
        None => "Unknown".to_owned(),
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str().to_lowercase()),
    };
    UsageResult {
        plan,
        quotas,
        ..UsageResult::default()
    }
}

#[cfg(test)]
mod tests;
