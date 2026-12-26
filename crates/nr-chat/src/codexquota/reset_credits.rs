//! Codex reset-credit listing and redemption (wham/rate-limit-reset-credits).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use super::{Endpoints, Error, FETCH_TIMEOUT, MAX_BODY_BYTES, transport_error};

/// One redeemable credit. `id` is never serialised outward: the dashboard gets
/// a selection token and the server maps it back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResetCredit {
    pub id: String,
    pub reset_type: String,
    pub status: String,
    pub granted_at: String,
    pub expires_at: String,
    pub title: String,
    pub desc: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResetCreditList {
    pub credits: Vec<ResetCredit>,
    pub available_count: i64,
}

/// A typed, client-readable failure; the dashboard renders `code` in a toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetCreditError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for ResetCreditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "codexquota: {} ({})", self.message, self.code)
    }
}

fn reset_error(status: u16, code: &'static str, message: impl Into<String>) -> ResetCreditError {
    ResetCreditError {
        status,
        code,
        message: message.into(),
    }
}

pub const OUTCOME_RESET: &str = "reset";
pub const OUTCOME_ALREADY_REDEEMED: &str = "alreadyRedeemed";

/// Re-authenticates a Codex connection and returns a fresh access token.
#[async_trait]
pub trait TokenRefresher: Send + Sync {
    async fn refresh(&self) -> Result<String, Error>;
}

/// Lower-case alphanumerics only, so `already_redeemed`, `alreadyRedeemed` and
/// `ALREADY REDEEMED` compare equal.
fn normalize_outcome(value: &str) -> String {
    value
        .trim()
        .to_lowercase()
        .chars()
        .filter(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        .collect()
}

fn extract_outcome(payload: &Value) -> String {
    if let Value::String(text) = payload {
        let normalized = normalize_outcome(text);
        if !normalized.is_empty() {
            return normalized;
        }
    }
    let Value::Object(record) = payload else {
        return String::new();
    };
    ["code", "outcome", "status", "result", "type"]
        .iter()
        .filter_map(|key| record.get(*key).and_then(Value::as_str))
        .map(normalize_outcome)
        .find(|normalized| !normalized.is_empty())
        .unwrap_or_default()
}

fn string_field(record: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| record.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn is_unavailable_reset_credit(record: &Map<String, Value>) -> bool {
    let status = normalize_outcome(&string_field(
        record,
        &["status", "state", "outcome", "result", "code"],
    ));
    matches!(
        status.as_str(),
        "consumed" | "redeeming" | "redeemed" | "used" | "expired" | "unavailable"
    ) || record.get("consumed").and_then(Value::as_bool) == Some(true)
        || record.get("redeemed").and_then(Value::as_bool) == Some(true)
        || record.get("available").and_then(Value::as_bool) == Some(false)
}

/// `None` when the key is absent everywhere; `Some("")` for an explicit null.
fn optional_timestamp(record: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        match record.get(*key) {
            None => {}
            Some(Value::Null) => return Some(String::new()),
            Some(Value::String(text)) => return Some(text.trim().to_owned()),
            Some(_) => {}
        }
    }
    None
}

fn parse_reset_credit(value: &Value, now: DateTime<Utc>) -> Option<ResetCredit> {
    let record = value.as_object()?;
    if record.is_empty() || is_unavailable_reset_credit(record) {
        return None;
    }
    let id = string_field(record, &["credit_id", "creditId", "id"]);
    if id.is_empty() {
        return None;
    }
    let mut credit = ResetCredit {
        id,
        reset_type: string_field(record, &["reset_type", "resetType"]),
        status: string_field(record, &["status", "state"]),
        granted_at: string_field(record, &["granted_at", "grantedAt"]),
        title: string_field(record, &["title"]),
        desc: string_field(record, &["description"]),
        ..ResetCredit::default()
    };
    if let Some(expires_at) = optional_timestamp(
        record,
        &["expires_at", "expiresAt", "expiration_at", "expirationAt"],
    )
    .filter(|expires_at| !expires_at.is_empty())
    {
        if DateTime::parse_from_rfc3339(&expires_at).is_ok_and(|parsed| parsed <= now) {
            return None;
        }
        credit.expires_at = expires_at;
    }
    Some(credit)
}

/// Codex has returned a bare array and several wrapped shapes.
fn reset_credit_candidates(payload: &Value) -> &[Value] {
    if let Value::Array(list) = payload {
        return list;
    }
    let Value::Object(record) = payload else {
        return &[];
    };
    [
        "credits",
        "reset_credits",
        "resetCredits",
        "rate_limit_reset_credits",
        "rateLimitResetCredits",
        "items",
        "data",
    ]
    .iter()
    .find_map(|key| record.get(*key).and_then(Value::as_array))
    .map_or(&[], Vec::as_slice)
}

fn numeric_field(record: &Map<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| match record.get(*key)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    })
}

/// The credits the user may redeem, soonest expiry first; no expiry sorts last.
pub fn parse_available_reset_credits(payload: &Value, now: DateTime<Utc>) -> ResetCreditList {
    let mut credits: Vec<ResetCredit> = reset_credit_candidates(payload)
        .iter()
        .filter_map(|item| parse_reset_credit(item, now))
        .collect();
    credits.sort_by_key(|credit| {
        DateTime::parse_from_rfc3339(&credit.expires_at)
            .ok()
            .map(|parsed| parsed.with_timezone(&Utc))
            .map_or((true, DateTime::<Utc>::MIN_UTC), |parsed| (false, parsed))
    });
    let mut available_count = credits.len() as i64;
    if let Value::Object(record) = payload
        && let Some(reported) = numeric_field(record, &["available_count", "availableCount"])
    {
        available_count = (reported as i64).max(0);
    }
    ResetCreditList {
        credits,
        available_count,
    }
}

/// Resolves the credit to redeem. A requested id must still be available,
/// otherwise the request is refused rather than redeeming a different credit.
pub fn select_reset_credit(
    list: &ResetCreditList,
    requested_id: &str,
) -> Result<ResetCredit, ResetCreditError> {
    let requested_id = requested_id.trim();
    if !requested_id.is_empty() {
        return list
            .credits
            .iter()
            .find(|credit| credit.id == requested_id)
            .cloned()
            .ok_or_else(|| {
                reset_error(
                    409,
                    "selected_credit_unavailable",
                    "The selected Codex reset credit is no longer available.",
                )
            });
    }
    list.credits.first().cloned().ok_or_else(no_credit_error)
}

fn no_credit_error() -> ResetCreditError {
    reset_error(409, "no_credit", "No Codex reset credits are available.")
}

fn nothing_to_reset_error() -> ResetCreditError {
    reset_error(
        409,
        "nothing_to_reset",
        "No exhausted Codex usage limit can be reset right now.",
    )
}

/// "alreadyRedeemed" is a success: the window was already reset. "no credit" and
/// "nothing to reset" stay distinct.
pub fn parse_consume_outcome(payload: &Value) -> Result<&'static str, ResetCreditError> {
    match extract_outcome(payload).as_str() {
        "reset" => Ok(OUTCOME_RESET),
        "alreadyredeemed" => Ok(OUTCOME_ALREADY_REDEEMED),
        "nocredit" | "nocredits" => Err(no_credit_error()),
        "nothingtoreset" => Err(nothing_to_reset_error()),
        _ => Err(reset_error(
            502,
            "unknown_reset_credit_response",
            "Codex returned an unknown reset-credit response.",
        )),
    }
}

/// Only the two refusals meaningful on their own; anything else is left to the
/// caller's status handling so a real 500 is not mislabelled "no credit".
pub fn known_consume_error(payload: &Value) -> Option<ResetCreditError> {
    match extract_outcome(payload).as_str() {
        "nocredit" | "nocredits" => Some(no_credit_error()),
        "nothingtoreset" => Some(nothing_to_reset_error()),
        _ => None,
    }
}

/// One wham call; a non-JSON body becomes the raw string (the outcome can be a
/// bare token) and an empty body is `Null`.
async fn do_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    access_token: &str,
    account_id: &str,
    body: Option<Vec<u8>>,
) -> Result<(u16, Value), Error> {
    let mut request = client
        .request(method, url)
        .timeout(FETCH_TIMEOUT)
        .bearer_auth(access_token)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json");
    if !account_id.is_empty() {
        request = request.header("chatgpt-account-id", account_id);
    }
    if let Some(body) = body {
        request = request.body(body);
    }
    let response = request
        .send()
        .await
        .map_err(|error| transport_error(url, &error))?;
    let status = response.status().as_u16();
    let raw = response
        .bytes()
        .await
        .map_err(|error| Error::Transport(format!("read reset-credit body: {error}")))?;
    let raw = &raw[..raw.len().min(MAX_BODY_BYTES)];
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Ok((status, Value::Null));
    }
    let payload = serde_json::from_slice(raw)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(raw).into_owned()));
    Ok((status, payload))
}

/// Runs `call`, and on 401/403 refreshes the token and runs it once more.
async fn with_auth_retry<F, Fut>(
    access_token: &str,
    refresh: Option<&dyn TokenRefresher>,
    call: F,
) -> Result<(u16, Value, String), Error>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<(u16, Value), Error>>,
{
    let (status, payload) = call(access_token.to_owned()).await?;
    let Some(refresh) = refresh.filter(|_| matches!(status, 401 | 403)) else {
        return Ok((status, payload, access_token.to_owned()));
    };
    let fresh = refresh.refresh().await?;
    let (status, payload) = call(fresh.clone()).await?;
    Ok((status, payload, fresh))
}

fn upstream_error(status: u16, payload: &Value) -> Error {
    known_consume_error(payload)
        .unwrap_or_else(|| {
            reset_error(
                status,
                "codex_reset_credit_upstream_error",
                format!("Codex reset-credit API returned HTTP {status}."),
            )
        })
        .into()
}

async fn list_with_refresh(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    access_token: &str,
    account_id: &str,
    refresh: Option<&dyn TokenRefresher>,
    now: DateTime<Utc>,
) -> Result<(ResetCreditList, String), Error> {
    let (status, payload, token) = with_auth_retry(access_token, refresh, |current| async move {
        do_request(
            client,
            reqwest::Method::GET,
            &endpoints.reset_credits,
            &current,
            account_id,
            None,
        )
        .await
    })
    .await?;
    if !(200..300).contains(&status) {
        return Err(upstream_error(status, &payload));
    }
    Ok((parse_available_reset_credits(&payload, now), token))
}

fn missing_token() -> Error {
    reset_error(
        401,
        "codex_access_token_missing",
        "Codex OAuth access token is missing.",
    )
    .into()
}

/// Reads the redeemable credits on a Codex account.
pub async fn list_reset_credits(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    access_token: &str,
    account_id: &str,
    refresh: Option<&dyn TokenRefresher>,
    now: DateTime<Utc>,
) -> Result<ResetCreditList, Error> {
    if access_token.is_empty() {
        return Err(missing_token());
    }
    list_with_refresh(client, endpoints, access_token, account_id, refresh, now)
        .await
        .map(|(list, _)| list)
}

/// Redeems one credit; an empty `requested_credit_id` takes the soonest-expiring one.
#[allow(clippy::too_many_arguments)]
pub async fn consume_reset_credit(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    access_token: &str,
    account_id: &str,
    idempotency_key: &str,
    requested_credit_id: &str,
    refresh: Option<&dyn TokenRefresher>,
    now: DateTime<Utc>,
) -> Result<(&'static str, ResetCredit), Error> {
    if access_token.is_empty() {
        return Err(missing_token());
    }
    if idempotency_key.is_empty() {
        return Err(reset_error(
            400,
            "idempotency_key_required",
            "An idempotency key is required to redeem a reset credit.",
        )
        .into());
    }
    // List first and select from what is redeemable; the refreshed token, if any,
    // carries into the consume so both calls agree on the account.
    let (list, token) =
        list_with_refresh(client, endpoints, access_token, account_id, refresh, now).await?;
    let credit = select_reset_credit(&list, requested_credit_id)?;
    let body = serde_json::to_vec(&json!({
        "redeem_request_id": idempotency_key,
        "credit_id": credit.id,
    }))
    .map_err(|error| Error::Decode(error.to_string()))?;
    // The same key is reused across the auth retry, so a 401 retry can never
    // redeem the credit twice.
    let (status, payload, _) = with_auth_retry(&token, refresh, |fresh| {
        let body = body.clone();
        async move {
            do_request(
                client,
                reqwest::Method::POST,
                &endpoints.consume_reset_credits,
                &fresh,
                account_id,
                Some(body),
            )
            .await
        }
    })
    .await?;
    if !(200..300).contains(&status) {
        return Err(upstream_error(status, &payload));
    }
    Ok((parse_consume_outcome(&payload)?, credit))
}
