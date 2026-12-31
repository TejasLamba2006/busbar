//! Live provider quota fetchers behind `GET /api/usage/{connectionId}`.

use std::time::Duration;

use reqwest::{Client, Method, header::HeaderMap};
use serde_json::{Map, Value, json};

mod antigravity;
mod autoclaw;
mod claude;
mod clinepass;
mod cloudflare;
mod codebuddy;
mod codex;
mod cursor;
mod deepseek;
mod dispatch;
mod free_pi;
mod freebuff;
mod glm;
mod google_ai_plan;
mod grokcli;
mod groq_commandcode;
mod jarvislabs;
mod kiro;
pub(crate) mod minimax;
mod ollama;
mod opencode_zen;
mod opendesign;
mod openrouter;
mod qoder;
mod zcode;
mod zed;

pub(super) type Obj = Map<String, Value>;

const USAGE_HTTP_TIMEOUT: Duration = Duration::from_secs(15);
/// Announced when a fetcher sets no `User-Agent` of its own.
pub(super) const USAGE_USER_AGENT: &str = "busbar";
const BODY_LIMIT: usize = 1 << 20;

/// Normalized provider usage response.
#[derive(Debug, Clone, Default)]
pub(super) struct UsageResult {
    pub plan: String,
    pub quotas: Obj,
    pub message: String,
    pub extra: Obj,
    /// Upstream handlers (qoder) answer `{message}` with no `quotas` key on error.
    pub bare: bool,
}

impl UsageResult {
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }

    pub fn plan_message(plan: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            plan: plan.into(),
            message: message.into(),
            ..Self::default()
        }
    }

    /// Plan + message + an explicit empty `quotas` key.
    pub fn empty(plan: impl Into<String>, message: impl Into<String>) -> Self {
        Self::plan_message(plan, message)
    }

    /// The dashboard hides the quota table whenever a message is set, so a
    /// message is attached only when there are no quota rows.
    pub fn to_response(&self) -> Value {
        let mut out = Obj::new();
        if !self.quotas.is_empty() {
            out.insert("plan".into(), json!(self.plan));
            out.insert("quotas".into(), Value::Object(self.quotas.clone()));
        } else if !self.message.is_empty() {
            out.insert("message".into(), json!(self.message));
            if !self.bare {
                out.insert("quotas".into(), json!({}));
            }
            if !self.plan.is_empty() {
                out.insert("plan".into(), json!(self.plan));
            }
        } else {
            out.insert("plan".into(), json!(self.plan));
            out.insert("quotas".into(), json!({}));
        }
        for (key, value) in &self.extra {
            out.insert(key.clone(), value.clone());
        }
        Value::Object(out)
    }
}

/// Access token, API key and `providerSpecificData` every fetcher starts from.
pub(super) fn usage_creds(data: &Value) -> (String, String, Obj) {
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let psd = data
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    (text("accessToken"), text("apiKey"), psd)
}

/// First non-blank trimmed string among `keys`.
pub(super) fn psd_str(psd: &Obj, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            psd.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_default()
        .to_owned()
}

/// Endpoint a connection actually dials: top-level `baseUrl`, else the PSD one.
pub(super) fn connection_base_url(data: &Value) -> String {
    let top = usage_str(data.get("baseUrl"));
    if !top.is_empty() {
        return top.to_owned();
    }
    usage_str(data.pointer("/providerSpecificData/baseUrl")).to_owned()
}

/// JSON-pointer lookup on an object (`Map` has no `pointer`).
pub(super) fn pointer<'a>(object: &'a Obj, path: &str) -> Option<&'a Value> {
    let rest = path.strip_prefix('/')?;
    let (head, tail) = rest.split_once('/').map_or((rest, ""), |(h, t)| (h, t));
    let value = object.get(head)?;
    if tail.is_empty() {
        Some(value)
    } else {
        value.pointer(&format!("/{tail}"))
    }
}

pub(super) fn usage_str(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

pub(super) fn first_non_empty<'a>(values: &[&'a str]) -> &'a str {
    values
        .iter()
        .copied()
        .find(|value| !value.trim().is_empty())
        .unwrap_or_default()
}

/// Finite number from a number, numeric string, or protobuf-json `{val: n}`.
pub(super) fn usage_finite_num(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64().filter(|n| n.is_finite()),
        Value::String(text) => text.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        Value::Object(object) => object
            .get("val")
            .and_then(|inner| usage_finite_num(Some(inner))),
        _ => None,
    }
}

pub(super) fn usage_num(value: Option<&Value>, fallback: f64) -> f64 {
    usage_finite_num(value).unwrap_or(fallback)
}

/// JSON number that prints as an integer when integral, like Go's encoder.
pub(super) fn jn(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.0e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// Mirrors upstream parseResetTime: unix s/ms, numeric strings, ISO strings
/// become RFC3339 UTC; anything else is empty.
pub(super) fn usage_reset_time(value: Option<&Value>) -> String {
    match value {
        Some(Value::Number(number)) => number.as_f64().map(reset_from_number).unwrap_or_default(),
        Some(Value::String(text)) => reset_from_text(text),
        _ => String::new(),
    }
}

fn reset_from_number(number: f64) -> String {
    if !number.is_finite() {
        return String::new();
    }
    let ms = if number < 1e12 {
        number * 1000.0
    } else {
        number
    };
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|time| time.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

fn reset_from_text(text: &str) -> String {
    use chrono::TimeZone;
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        return text
            .parse::<f64>()
            .map(reset_from_number)
            .unwrap_or_default();
    }
    if let Ok(time) = chrono::DateTime::parse_from_rfc3339(text) {
        return time
            .with_timezone(&chrono::Utc)
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
    }
    // Naive datetimes parse in the server-local zone, like JS `new Date(str)`.
    let naive = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S")
        .ok()
        .or_else(|| {
            chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()
                .and_then(|date| date.and_hms_opt(0, 0, 0))
        });
    naive
        .and_then(|naive| chrono::Local.from_local_datetime(&naive).earliest())
        .map(|time| {
            time.with_timezone(&chrono::Utc)
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string()
        })
        .unwrap_or_default()
}

/// `{used,total,resetAt,unlimited,remainingPercentage}` row.
pub(super) fn usage_quota(used: f64, total: f64, reset_at: &str) -> Obj {
    let used = used.max(0.0);
    let total = total.max(0.0);
    let mut row = Obj::new();
    row.insert("used".into(), jn(used));
    row.insert("total".into(), jn(total));
    row.insert(
        "resetAt".into(),
        if reset_at.is_empty() {
            Value::Null
        } else {
            json!(reset_at)
        },
    );
    row.insert("unlimited".into(), json!(false));
    let remaining = if total > 0.0 {
        (total - used).max(0.0) / total * 100.0
    } else {
        0.0
    };
    row.insert("remainingPercentage".into(), jn(remaining));
    row
}

/// `": <first 120 bytes of body>"`, or empty, for upstream error messages.
pub(super) fn snippet(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let mut end = text.len().min(120);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(": {}", &text[..end])
}

/// Transport failure; `timeout` distinguishes "no answer at all" from a slow one.
#[derive(Debug, Clone)]
pub(super) struct UsageError {
    pub message: String,
    pub timeout: bool,
}

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<UsageError> for String {
    fn from(error: UsageError) -> Self {
        error.message
    }
}

pub(super) struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

/// One bounded upstream request; the error is the transport message.
pub(super) async fn usage_do(
    client: &impl busbar_chat::egress_client::Dial,
    method: Method,
    url: &str,
    headers: &[(&str, String)],
    body: Option<Vec<u8>>,
) -> Result<Reply, UsageError> {
    let mut request = busbar_chat::egress_client::Dial::request(client, method, url).timeout(USAGE_HTTP_TIMEOUT);
    let mut has_agent = false;
    for (name, value) in headers {
        has_agent |= name.eq_ignore_ascii_case("user-agent");
        request = request.header(*name, value);
    }
    if !has_agent {
        request = request.header("User-Agent", USAGE_USER_AGENT);
    }
    if let Some(body) = body {
        request = request.body(body);
    }
    let failed = |error: reqwest::Error| UsageError {
        timeout: error.is_timeout(),
        message: error.to_string(),
    };
    let response = request.send().await.map_err(failed)?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let mut body = response.bytes().await.map_err(failed)?.to_vec();
    body.truncate(BODY_LIMIT);
    Ok(Reply {
        status,
        headers,
        body,
    })
}

pub(super) async fn usage_get(
    client: &Client,
    url: &str,
    headers: &[(&str, String)],
) -> Result<Reply, UsageError> {
    usage_do(client, Method::GET, url, headers, None).await
}

/// POST a JSON payload; `None` body is sent empty.
pub(super) async fn usage_post(
    client: &Client,
    url: &str,
    payload: Option<&Value>,
    headers: &[(&str, String)],
) -> Result<(u16, Option<Obj>), UsageError> {
    let body = payload.map(|value| value.to_string().into_bytes());
    let reply = usage_do(client, Method::POST, url, headers, body).await?;
    Ok((reply.status, usage_json(&reply.body)))
}

/// Parses a JSON object body; anything else is `None`.
pub(super) fn usage_json(body: &[u8]) -> Option<Obj> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    }
}

pub(super) use claude::{
    claude_headers, claude_usage_available, forget_window as forget_claude_usage_window,
};
pub(super) use glm::fetch_glm_reset_cards;
pub(super) use zcode::{claim_plan, claimable_plans};

#[cfg(test)]
pub(super) async fn antigravity_test_server() -> testutil::Mock {
    antigravity::tests::hydrogen_server().await
}

#[cfg(test)]
pub(super) fn ollama_urls(base: &str) -> ollama::OllamaUrls {
    ollama::OllamaUrls {
        usage: format!("{base}/api/usage"),
        me: format!("{base}/api/me"),
        balance: format!("{base}/api/balance"),
    }
}
pub(crate) use dispatch::Endpoints;
pub(super) use dispatch::{apply_minimax_lease, fetch_antigravity_usage, fetch_provider_usage};

pub(in crate::usage) use claude::{fetch_claude_usage, with_seen_windows};
pub use claude::{ClaudeUrls, ReactiveUsageError, fetch_reactive_usage as fetch_reactive_claude_usage};

#[cfg(test)]
mod provider_tests;
#[cfg(test)]
pub(super) mod testutil;
