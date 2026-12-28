//! Codex (ChatGPT) rate-limit windows from the wham/usage endpoint, shared by the
//! dashboard quota tracker and the chat-side quota-aware picker.

mod reset_credits;
mod subscription;
#[cfg(test)]
mod tests;

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

pub use reset_credits::{
    OUTCOME_ALREADY_REDEEMED, OUTCOME_RESET, ResetCredit, ResetCreditError, ResetCreditList,
    TokenRefresher, consume_reset_credit, list_reset_credits, parse_available_reset_credits,
    parse_consume_outcome, select_reset_credit,
};
pub use subscription::{Subscription, fetch_subscription, normalize_plan, parse_subscription};

pub const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
pub const SUBSCRIPTION_URL: &str = "https://chatgpt.com/backend-api/accounts/check/v4-2023-04-27";
pub const RESET_CREDITS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
pub const CONSUME_RESET_CREDITS_URL: &str =
    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume";

pub(crate) const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const MAX_BODY_BYTES: usize = 1 << 20;

/// Endpoint set; tests point it at a local server.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub usage: String,
    pub subscription: String,
    pub reset_credits: String,
    pub consume_reset_credits: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            usage: USAGE_URL.into(),
            subscription: SUBSCRIPTION_URL.into(),
            reset_credits: RESET_CREDITS_URL.into(),
            consume_reset_credits: CONSUME_RESET_CREDITS_URL.into(),
        }
    }
}

#[derive(Debug)]
pub enum Error {
    /// Non-2xx wham response; callers fail open on it.
    Status(u16),
    /// A refused CONNECT tunnel, not the provider rejecting the credential.
    ProxyRefused {
        url: String,
        source: String,
    },
    Transport(String),
    Decode(String),
    MissingToken(&'static str),
    Reset(ResetCreditError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(status) => {
                write!(f, "codexquota.Fetch: wham usage returned status {status}")
            }
            Self::ProxyRefused { url, source } => write!(
                f,
                "codexquota.Fetch: {url} unreachable — the configured HTTP(S)_PROXY refused the tunnel and a direct connection also failed: {source}"
            ),
            Self::Transport(message) => write!(f, "codexquota: {message}"),
            Self::Decode(message) => write!(f, "codexquota: decode: {message}"),
            Self::MissingToken(who) => write!(f, "codexquota.{who}: missing access token"),
            Self::Reset(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<ResetCreditError> for Error {
    fn from(error: ResetCreditError) -> Self {
        Self::Reset(error)
    }
}

/// Reads the transport's rendering of a refused CONNECT tunnel, which carries
/// the reason phrase as its text.
pub fn proxy_refused(message: &str) -> bool {
    message.to_lowercase().contains("forbidden")
}

pub(crate) fn transport_error(url: &str, error: &reqwest::Error) -> Error {
    let message = error_chain(error);
    if proxy_refused(&message) {
        Error::ProxyRefused {
            url: url.to_owned(),
            source: message,
        }
    } else {
        Error::Transport(message)
    }
}

fn error_chain(error: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

/// One Codex rate-limit window; `used_percent` is 0..=100.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub used_percent: f64,
    pub reset_at: Option<DateTime<Utc>>,
}

impl Window {
    pub fn remaining(&self) -> f64 {
        (100.0 - self.used_percent).max(0.0)
    }
}

/// Remaining percentage of an optional window; 0 for none.
pub fn remaining(window: Option<&Window>) -> f64 {
    window.map_or(0.0, Window::remaining)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Usage {
    pub plan: String,
    /// Upstream's verdict, `None` when the response omitted it: only an
    /// explicit `false` proves a usage-limit block was lifted out of band.
    pub limit_reached: Option<bool>,
    pub session: Option<Window>,
    pub weekly: Option<Window>,
    pub review_session: Option<Window>,
    pub review_weekly: Option<Window>,
    pub spark_session: Option<Window>,
    pub spark_weekly: Option<Window>,
    pub reset_credits: i64,
}

#[derive(Deserialize, Default, Clone)]
struct WireWindow {
    used_percent: Option<f64>,
    percent_used: Option<f64>,
    reset_at: Option<Value>,
    resets_at: Option<Value>,
    #[serde(rename = "resetAt")]
    reset_at_alt: Option<Value>,
}

#[derive(Deserialize, Default, Clone)]
struct WireRateLimit {
    limit_reached: Option<bool>,
    rate_limit: Option<Box<WireRateLimit>>,
    primary_window: Option<WireWindow>,
    primary: Option<WireWindow>,
    secondary_window: Option<WireWindow>,
    secondary: Option<WireWindow>,
}

impl WireRateLimit {
    /// A nested `rate_limit` wins, else self.
    fn body(&self) -> &WireRateLimit {
        self.rate_limit.as_deref().unwrap_or(self)
    }

    /// Upstream checks the unwrapped body first and falls back to the outer one.
    fn primary(&self) -> Option<&WireWindow> {
        let body = self.body();
        body.primary_window
            .as_ref()
            .or(body.primary.as_ref())
            .or(self.primary_window.as_ref())
            .or(self.primary.as_ref())
    }

    fn secondary(&self) -> Option<&WireWindow> {
        let body = self.body();
        body.secondary_window
            .as_ref()
            .or(body.secondary.as_ref())
            .or(self.secondary_window.as_ref())
            .or(self.secondary.as_ref())
    }
}

#[derive(Deserialize, Default)]
struct WireSummary {
    plan: Option<String>,
}

#[derive(Deserialize, Default)]
struct WireResetCredits {
    available_count: Option<Value>,
}

#[derive(Deserialize, Default)]
struct WireUsage {
    plan_type: Option<String>,
    summary: Option<WireSummary>,
    rate_limit: Option<WireRateLimit>,
    rate_limits: Option<WireRateLimit>,
    rate_limits_by_limit_id: Option<std::collections::HashMap<String, WireRateLimit>>,
    code_review_rate_limit: Option<WireRateLimit>,
    review_rate_limit: Option<WireRateLimit>,
    spark_rate_limit: Option<WireRateLimit>,
    #[serde(rename = "gpt_5_3_codex_spark_rate_limit")]
    gpt53_spark_rate_limit: Option<WireRateLimit>,
    additional_rate_limits: Option<Vec<serde_json::Map<String, Value>>>,
    rate_limit_reset_credits: Option<WireResetCredits>,
}

impl WireUsage {
    fn by_id(&self, key: &str) -> Option<&WireRateLimit> {
        self.rate_limits_by_limit_id.as_ref()?.get(key)
    }

    fn main_rate_limit(&self) -> Option<&WireRateLimit> {
        self.rate_limit
            .as_ref()
            .or(self.rate_limits.as_ref())
            .or_else(|| self.by_id("codex"))
    }

    fn review_rate_limit(&self) -> Option<WireRateLimit> {
        if let Some(limit) = self
            .code_review_rate_limit
            .as_ref()
            .or(self.review_rate_limit.as_ref())
        {
            return Some(limit.clone());
        }
        for key in ["code_review", "codex_review", "review"] {
            if let Some(limit) = self.by_id(key) {
                return Some(limit.clone());
            }
        }
        find_additional(self.additional_rate_limits.as_deref(), |id| {
            matches!(id, "code_review" | "codex_review" | "review") || id.contains("review")
        })
    }

    fn spark_rate_limit(&self) -> Option<WireRateLimit> {
        if let Some(limit) = self
            .spark_rate_limit
            .as_ref()
            .or(self.gpt53_spark_rate_limit.as_ref())
        {
            return Some(limit.clone());
        }
        for key in ["gpt-5.3-codex-spark", "gpt_5_3_codex_spark", "spark"] {
            if let Some(limit) = self.by_id(key) {
                return Some(limit.clone());
            }
        }
        find_additional(self.additional_rate_limits.as_deref(), |id| {
            id.contains("spark") || id.contains("5.3-codex-spark")
        })
    }
}

/// First `additional_rate_limits` entry whose limit_name / metered_feature / id matches.
fn find_additional(
    entries: Option<&[serde_json::Map<String, Value>]>,
    matches: impl Fn(&str) -> bool,
) -> Option<WireRateLimit> {
    entries?.iter().find_map(|entry| {
        let id = ["limit_name", "metered_feature", "id"]
            .iter()
            .find_map(|key| {
                entry
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_default()
            .to_lowercase();
        if !matches(&id) {
            return None;
        }
        serde_json::from_value(Value::Object(entry.clone())).ok()
    })
}

/// Decodes a wham/usage response body.
pub fn parse_usage(body: &[u8]) -> Result<Usage, Error> {
    let wire: WireUsage =
        serde_json::from_slice(body).map_err(|error| Error::Decode(error.to_string()))?;
    let main = wire.main_rate_limit();
    let review = wire.review_rate_limit();
    let spark = wire.spark_rate_limit();
    let plan = wire
        .plan_type
        .as_deref()
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
        .or_else(|| {
            wire.summary
                .as_ref()
                .and_then(|summary| summary.plan.as_deref())
                .map(str::trim)
                .filter(|plan| !plan.is_empty())
        })
        .unwrap_or("unknown")
        .to_owned();
    Ok(Usage {
        plan,
        limit_reached: main.and_then(|limit| limit.body().limit_reached),
        session: to_window(main.and_then(WireRateLimit::primary)),
        weekly: to_window(main.and_then(WireRateLimit::secondary)),
        review_session: to_window(review.as_ref().and_then(WireRateLimit::primary)),
        review_weekly: to_window(review.as_ref().and_then(WireRateLimit::secondary)),
        spark_session: to_window(spark.as_ref().and_then(WireRateLimit::primary)),
        spark_weekly: to_window(spark.as_ref().and_then(WireRateLimit::secondary)),
        reset_credits: wire
            .rate_limit_reset_credits
            .as_ref()
            .and_then(|credits| credits.available_count.as_ref())
            .map_or(0, |count| finite_num(count).max(0.0) as i64),
    })
}

/// A missing window stays `None`: upstream never fabricates a window the account lacks.
fn to_window(wire: Option<&WireWindow>) -> Option<Window> {
    let wire = wire?;
    let used = wire.used_percent.or(wire.percent_used).unwrap_or(0.0);
    let used = if used.is_finite() { used } else { 0.0 };
    let reset_at = [&wire.reset_at, &wire.resets_at, &wire.reset_at_alt]
        .into_iter()
        .flatten()
        .find_map(parse_reset_time);
    Some(Window {
        used_percent: used.clamp(0.0, 100.0),
        reset_at,
    })
}

/// Unix seconds below 1e12, milliseconds above, numeric strings by the same
/// rule, ISO strings as dates; `None` on anything unparseable.
pub fn parse_reset_time(value: &Value) -> Option<DateTime<Utc>> {
    match value {
        Value::Number(number) => epoch_ms(number.as_f64().filter(|value| value.is_finite())?),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            if text.bytes().all(|byte| byte.is_ascii_digit()) {
                return epoch_ms(text.parse::<f64>().ok()?);
            }
            if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
                return Some(parsed.with_timezone(&Utc));
            }
            if let Ok(parsed) = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S") {
                return Some(parsed.and_utc());
            }
            chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()
                .and_then(|date| date.and_hms_opt(0, 0, 0))
                .map(|date| date.and_utc())
        }
        _ => None,
    }
}

fn epoch_ms(value: f64) -> Option<DateTime<Utc>> {
    let ms = if value < 1e12 { value * 1000.0 } else { value };
    DateTime::from_timestamp_millis(ms as i64)
}

/// Number, numeric string, or a protobuf-json `{val: n}` envelope; 0 otherwise.
pub fn finite_num(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number
            .as_f64()
            .filter(|value| value.is_finite())
            .unwrap_or(0.0),
        Value::String(text) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .unwrap_or(0.0),
        Value::Object(map) => map.get("val").map_or(0.0, finite_num),
        _ => 0.0,
    }
}

/// Reads live quota for a Codex access token. Sends exactly
/// `Authorization: Bearer` and `Accept: application/json`: this endpoint
/// authenticates on the bearer alone and does not want the executor's CLI identity.
pub async fn fetch(
    client: &impl crate::egress_client::Dial,
    endpoints: &Endpoints,
    access_token: &str,
) -> Result<Usage, Error> {
    if access_token.trim().is_empty() {
        return Err(Error::MissingToken("Fetch"));
    }
    let body = get_bounded(client, &endpoints.usage, access_token).await?;
    parse_usage(&body)
}

pub(crate) async fn get_bounded(
    client: &impl crate::egress_client::Dial,
    url: &str,
    access_token: &str,
) -> Result<Vec<u8>, Error> {
    let response = client
        .get(url)
        .timeout(FETCH_TIMEOUT)
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|error| transport_error(url, &error))?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|error| Error::Transport(format!("read body: {error}")))?;
    if !status.is_success() {
        return Err(Error::Status(status.as_u16()));
    }
    Ok(body[..body.len().min(MAX_BODY_BYTES)].to_vec())
}
