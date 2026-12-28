//! OAuth token info parsed from a connection's `data` JSON (Go `auth/token.go`).

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::{Map, Value};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenInfo {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: String,
    pub token_type: String,
    pub scope: String,
}

/// Provider-specific OAuth configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderSpecificData {
    pub client_id: String,
    pub client_secret: String,
    pub token_url: String,
    pub scope: String,
}

/// A string field; anything that is not a string reads as empty.
pub fn get_string(map: Option<&Map<String, Value>>, key: &str) -> String {
    map.and_then(|map| map.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// A numeric field truncated toward zero; anything that is not a number reads as 0.
pub fn get_int(map: Option<&Map<String, Value>>, key: &str) -> i64 {
    match map.and_then(|map| map.get(key)) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64))
            .unwrap_or(0),
        _ => 0,
    }
}

fn parse_object(data: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str::<Value>(data) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("parse connection data: not a JSON object".into()),
        Err(error) => Err(format!("parse connection data: {error}")),
    }
}

pub fn parse_token_from_connection(data: &str) -> Result<TokenInfo, String> {
    let raw = parse_object(data)?;
    let field = |key: &str| get_string(Some(&raw), key);
    Ok(TokenInfo { access_token: field("accessToken"), refresh_token: field("refreshToken"), expires_at: field("expiresAt"), token_type: field("tokenType"), scope: field("scope") })
}

pub fn parse_provider_specific_data(data: &str) -> Result<ProviderSpecificData, String> {
    let raw = parse_object(data)?;
    let psd = raw.get("providerSpecificData").and_then(Value::as_object).ok_or("no providerSpecificData found")?;
    let field = |key: &str| get_string(Some(psd), key);
    Ok(ProviderSpecificData { client_id: field("clientId"), client_secret: field("clientSecret"), token_url: field("tokenEndpoint"), scope: field("scope") })
}

pub fn is_token_expired(token: &TokenInfo) -> bool {
    if token.expires_at.is_empty() { return false; }
    match DateTime::parse_from_rfc3339(&token.expires_at) {
        Ok(expiry) => Utc::now() + Duration::minutes(5) > expiry.with_timezone(&Utc),
        Err(_) => true,
    }
}


/// Exchanges a refresh token for a new access token.
pub async fn refresh_token(
    http: &reqwest::Client,
    token: &TokenInfo,
    psd: &ProviderSpecificData,
) -> Result<TokenInfo, String> {
    if token.refresh_token.is_empty() {
        return Err("no refresh token available".into());
    }
    if psd.token_url.is_empty() {
        return Err("no token endpoint configured".into());
    }
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", token.refresh_token.as_str()),
    ];
    for (name, value) in [
        ("client_id", &psd.client_id),
        ("client_secret", &psd.client_secret),
        ("scope", &psd.scope),
    ] {
        if !value.is_empty() {
            form.push((name, value.as_str()));
        }
    }
    let response = http
        .post(&psd.token_url)
        .timeout(std::time::Duration::from_secs(10))
        .form(&form)
        .send()
        .await
        .map_err(|error| format!("refresh request failed: {error}"))?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("read refresh response: {error}"))?;
    if status.as_u16() != 200 {
        let text = String::from_utf8_lossy(&body[..body.len().min(200)]);
        return Err(format!("refresh returned {}: {text}", status.as_u16()));
    }
    let result = parse_object(&String::from_utf8_lossy(&body))
        .map_err(|_| "parse refresh response: invalid JSON".to_owned())?;
    let mut renewed = TokenInfo {
        access_token: get_string(Some(&result), "access_token"),
        refresh_token: get_string(Some(&result), "refresh_token"),
        token_type: get_string(Some(&result), "token_type"),
        ..TokenInfo::default()
    };
    if renewed.refresh_token.is_empty() {
        renewed.refresh_token.clone_from(&token.refresh_token);
    }
    let expires_in = get_int(Some(&result), "expires_in");
    if expires_in > 0 {
        renewed.expires_at =
            (Utc::now() + Duration::seconds(expires_in)).to_rfc3339_opts(SecondsFormat::Secs, true);
    }
    Ok(renewed)
}
