//! Google AI Ultra plan token endpoint with DPoP-bound refresh tokens
//! (Go `proxy/oauth/google_ai_plan.go`).

use crate::dpop::{DpopKey, PSD_FIELD, random_jti};
use chrono::Utc;
use busbar_auth::token_refresh::RefreshedToken;
use busbar_core::Error;
use serde_json::{Map, Value, json};
use std::time::Duration;

const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);
const NONCE_FIELD: &str = "dpopNonce";
const MAX_BODY: usize = 1 << 20;
pub(crate) const DEFAULT_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// What a test configures instead of the process environment, which parallel tests share.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestConfig {
    pub client_id: String,
    pub client_secret: String,
    pub token_url: Option<String>,
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_CONFIG: TestConfig;
}

/// `GOOGLE_AI_PLAN_TOKEN_URL` overrides the endpoint (tests, mirrors).
pub(crate) fn token_endpoint() -> String {
    #[cfg(test)]
    if let Ok(Some(url)) = TEST_CONFIG.try_with(|config| config.token_url.clone()) {
        return url;
    }
    std::env::var("GOOGLE_AI_PLAN_TOKEN_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_TOKEN_URL.to_owned())
}

/// Public client credentials, read per call so an env-only credential needs no restart.
pub(crate) fn client() -> (String, String) {
    #[cfg(test)]
    if let Ok(pair) =
        TEST_CONFIG.try_with(|config| (config.client_id.clone(), config.client_secret.clone()))
    {
        return pair;
    }
    let env = |name: &str| {
        std::env::var(name)
            .map(|value| value.trim().to_owned())
            .unwrap_or_default()
    };
    (
        env("GOOGLE_AI_PLAN_OAUTH_CLIENT_ID"),
        env("GOOGLE_AI_PLAN_OAUTH_CLIENT_SECRET"),
    )
}

/// What the token endpoint answered, flattened.
#[derive(Default)]
pub(crate) struct Answer {
    pub status: u16,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub scope: String,
    pub error: String,
    pub error_desc: String,
    pub nonce: String,
    pub server_time: i64,
}

pub(crate) async fn post_token(
    http: &reqwest::Client,
    token_url: &str,
    mut form: Vec<(&str, String)>,
    proof: &str,
) -> Answer {
    let (client_id, client_secret) = client();
    form.push(("client_id", client_id));
    if !client_secret.is_empty() {
        form.push(("client_secret", client_secret));
    }
    let response = match http
        .post(token_url)
        .timeout(REFRESH_TIMEOUT)
        .header("Accept", "application/json")
        .header("DPoP", proof)
        .form(&form)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return Answer {
                status: 502,
                error: "transport".into(),
                error_desc: error.to_string(),
                ..Answer::default()
            };
        }
    };
    let status = response.status().as_u16();
    let nonce = response
        .headers()
        .get("dpop-nonce")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .trim()
        .to_owned();
    let server_time = response
        .headers()
        .get("date")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| chrono::DateTime::parse_from_rfc2822(value).ok())
        .map_or(0, |time| time.timestamp());
    let mut body = response.bytes().await.unwrap_or_default().to_vec();
    body.truncate(MAX_BODY);
    let wire: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let text = |key: &str| wire.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    Answer {
        status,
        access_token: text("access_token"),
        refresh_token: text("refresh_token"),
        expires_in: wire.get("expires_in").and_then(Value::as_i64).unwrap_or(0),
        scope: text("scope"),
        error: text("error"),
        error_desc: text("error_description"),
        nonce,
        server_time,
    }
}

fn error_body(answer: &Answer) -> String {
    let detail = if answer.error_desc.is_empty() {
        &answer.error
    } else {
        &answer.error_desc
    };
    if detail.is_empty() {
        format!("google-ai-plan: token endpoint returned {}", answer.status)
    } else {
        format!(
            "google-ai-plan: token endpoint returned {}: {detail}",
            answer.status
        )
    }
}

/// A refreshed grant plus the `providerSpecificData` to keep (with the newest DPoP nonce).
pub(crate) struct Refreshed {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub scope: String,
    pub provider_specific_data: Map<String, Value>,
}

/// Redeems a refresh token with a DPoP proof, retrying once for a server nonce and once for a
/// clock-skew correction. `invalid_grant` is terminal.
pub(crate) async fn refresh_grant(
    http: &reqwest::Client,
    token_url: &str,
    refresh_token: &str,
    psd: &Map<String, Value>,
) -> Result<Refreshed, Error> {
    if refresh_token.is_empty() {
        return Err(Error::BadRequest(
            "google-ai-plan: refresh_token is required".into(),
        ));
    }
    let key = psd
        .get(PSD_FIELD)
        .and_then(Value::as_str)
        .and_then(DpopKey::from_psd_json)
        .ok_or_else(|| Error::Upstream {
            status: 400,
            body: "google-ai-plan: connection has no DPoP key (unrecoverable_refresh_error), sign in again".into(),
        })?;
    let mut nonce = psd
        .get(NONCE_FIELD)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let (mut nonce_retried, mut clock_retried) = (false, false);
    let mut clock_offset = 0i64;
    loop {
        let proof = key.proof(token_url, &random_jti(), Utc::now().timestamp() + clock_offset, &nonce);
        let answer = post_token(
            http,
            token_url,
            vec![
                ("grant_type", "refresh_token".to_owned()),
                ("refresh_token", refresh_token.to_owned()),
            ],
            &proof,
        )
        .await;
        if answer.status == 200 && !answer.access_token.is_empty() && answer.expires_in > 0 {
            let mut kept = psd.clone();
            if !answer.nonce.is_empty() {
                kept.insert(NONCE_FIELD.into(), json!(answer.nonce));
            }
            return Ok(Refreshed {
                refresh_token: if answer.refresh_token.is_empty() {
                    refresh_token.to_owned()
                } else {
                    answer.refresh_token
                },
                access_token: answer.access_token,
                expires_in: answer.expires_in,
                scope: answer.scope,
                provider_specific_data: kept,
            });
        }
        if answer.status == 400
            && answer.error == "use_dpop_nonce"
            && !answer.nonce.is_empty()
            && answer.nonce != nonce
            && !nonce_retried
        {
            nonce_retried = true;
            nonce = answer.nonce;
            continue;
        }
        if answer.status == 400
            && answer.error == "invalid_dpop_proof"
            && answer.server_time > 0
            && !clock_retried
        {
            clock_retried = true;
            clock_offset = answer.server_time - Utc::now().timestamp();
            continue;
        }
        if answer.error == "invalid_grant" {
            return Err(Error::Upstream {
                status: answer.status,
                body: format!("google-ai-plan: grant ended ({}), sign in again", answer.error),
            });
        }
        return Err(Error::Upstream {
            status: answer.status,
            body: error_body(&answer),
        });
    }
}

/// `TokenRefresher` entry point for the `google-ai-plan` provider.
pub(crate) async fn refresh(
    http: &reqwest::Client,
    endpoint: Option<&str>,
    connection: &Map<String, Value>,
) -> Result<RefreshedToken, Error> {
    let refresh_token = connection
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let psd = connection
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let url = endpoint.map_or_else(token_endpoint, str::to_owned);
    let refreshed = refresh_grant(http, &url, refresh_token, &psd).await?;
    let mut extra = Map::new();
    if !refreshed.scope.is_empty() {
        extra.insert("scope".into(), json!(refreshed.scope));
    }
    extra.insert(
        "providerSpecificData".into(),
        Value::Object(refreshed.provider_specific_data),
    );
    Ok(RefreshedToken {
        access_token: refreshed.access_token,
        refresh_token: Some(refreshed.refresh_token),
        expires_at: Some(Utc::now().timestamp().saturating_add(refreshed.expires_in)),
        extra,
    })
}
