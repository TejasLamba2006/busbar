//! Zed's two-stage auth (Go `zed_auth.go`): a long-lived account credential is traded for a
//! short-lived LLM token; the token is trusted until it expires and a new one is minted when it
//! is not. Parallel requests for one credential share a single mint.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method};
use busbar_core::Error;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::net::{Net, read_bounded};
use crate::ExecRequest;

pub(super) const DEFAULT_ORIGIN: &str = "https://cloud.zed.dev";
pub(super) const LLM_TOKENS_PATH: &str = "/client/llm_tokens";
pub(super) const MODELS_PATH: &str = "/models";
pub(super) const COMPLETIONS_PATH: &str = "/completions";
pub(super) const SYSTEM_ID_HEADER: &str = "x-zed-system-id";

/// Bounds a cached LLM token whose JWT carries no readable expiry.
const LLM_TOKEN_TTL_SECS: i64 = 30 * 60;
/// Retires a token slightly before its stated expiry so a request never starts on one that dies
/// mid-flight.
const LLM_TOKEN_SKEW_SECS: i64 = 60;
const MINT_BODY_LIMIT: usize = 1 << 20;

/// The per-connection values the Zed API needs (Go `providers.ZedCredentials`).
#[derive(Debug, Clone, Default)]
pub(super) struct Creds {
    /// The stored account token: a JSON blob Zed issued, or a bare token; sent verbatim.
    pub access_token: String,
    pub user_id: String,
    pub organization_id: String,
    pub system_id: String,
}

impl Creds {
    pub(super) fn from_request(req: &ExecRequest) -> Self {
        let field = |key: &str| {
            req.conn_data
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            access_token: req.credential.clone(),
            user_id: field("userId"),
            organization_id: field("organizationId"),
            system_id: field("systemId"),
        }
    }

    /// Layer-1 `Authorization`: `{user_id} {access_token}`, the blob verbatim (Zed validates the
    /// whole envelope, not its inner token).
    pub(super) fn auth_header(&self) -> String {
        format!("{} {}", self.user_id, self.access_token.trim())
    }

    /// Identifies one credential on one origin. The access token is hashed so the raw credential
    /// never becomes a map key.
    pub(super) fn cache_key(&self, origin: &str) -> String {
        let digest = Sha256::digest(self.access_token.as_bytes());
        format!(
            "{origin}|{}|{}|{}",
            self.user_id,
            self.organization_id,
            hex::encode(digest)
        )
    }

    pub(super) fn apply_system_id(&self, headers: &mut HeaderMap) {
        if !self.system_id.is_empty()
            && let Ok(value) = HeaderValue::from_str(&self.system_id)
        {
            headers.insert(SYSTEM_ID_HEADER, value);
        }
    }
}

/// A non-200 answer to the token exchange, relayed to the client as the upstream gave it.
#[derive(Debug)]
pub(super) struct Rejection {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Debug)]
pub(super) enum TokenError {
    Rejected(Rejection),
    Failed(Error),
}

impl From<Error> for TokenError {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

struct CachedToken {
    token: String,
    expires_at: i64,
}

static TOKENS: LazyLock<Mutex<HashMap<String, CachedToken>>> = LazyLock::new(Default::default);
static FLIGHTS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);

/// The lock that serializes one cold fetch per key; the loser of the race finds the winner's
/// result in the cache instead of repeating the call.
pub(super) fn flight(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    FLIGHTS.lock().entry(key.to_owned()).or_default().clone()
}

pub(super) fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

fn cached(key: &str) -> Option<String> {
    TOKENS
        .lock()
        .get(key)
        .filter(|entry| now_unix() < entry.expires_at)
        .map(|entry| entry.token.clone())
}

/// A valid layer-2 token: the cached one, or a fresh mint when the cache is cold or expired.
/// `rejected` is a token the cloud just refused; a cached token equal to it is not trusted even
/// though its `exp` claim says otherwise, while a different cached token (another request already
/// refreshed it) is reused instead of minting again.
pub(super) async fn llm_token(
    net: &Net,
    creds: &Creds,
    rejected: Option<&str>,
) -> Result<String, TokenError> {
    let key = creds.cache_key(&net.origin);
    if rejected.is_none()
        && let Some(token) = cached(&key)
    {
        return Ok(token);
    }
    let turn = flight(&format!("token|{key}"));
    let _turn = turn.lock().await;
    if let Some(token) = cached(&key)
        && Some(token.as_str()) != rejected
    {
        return Ok(token);
    }
    let (token, expires_at) = mint(net, creds).await?;
    TOKENS.lock().insert(
        key,
        CachedToken {
            token: token.clone(),
            expires_at,
        },
    );
    Ok(token)
}

/// Exchanges the account token for an LLM token (Go `zedMintLLMToken`).
async fn mint(net: &Net, creds: &Creds) -> Result<(String, i64), TokenError> {
    let payload = serde_json::to_vec(&json!({"organization_id": creds.organization_id}))
        .map_err(|error| Error::Internal(format!("zed: marshal llm token request: {error}")))?;
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        http::header::AUTHORIZATION,
        HeaderValue::from_str(&creds.auth_header())
            .map_err(|_| Error::bad_request("zed: credential is not a valid header value"))?,
    );
    creds.apply_system_id(&mut headers);
    let response = net
        .send(Method::POST, LLM_TOKENS_PATH, headers, Some(payload))
        .await?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let raw = read_bounded(
        response,
        MINT_BODY_LIMIT,
        crate::stall::resolve_stall_timeout(),
    )
    .await?;
    if status != 200 {
        return Err(TokenError::Rejected(Rejection {
            status,
            headers,
            body: raw,
        }));
    }
    let parsed: Value = serde_json::from_slice(&raw)
        .map_err(|error| Error::Transport(format!("zed: parse llm token response: {error}")))?;
    let token = parsed
        .get("token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if token.is_empty() {
        return Err(TokenError::Rejected(Rejection {
            status: 502,
            headers,
            body: Bytes::from_static(
                br#"{"error":{"message":"zed: llm token response carried no token","type":"upstream_error","code":502}}"#,
            ),
        }));
    }
    Ok((token.to_owned(), token_expiry(token, now_unix())))
}

/// The JWT's `exp` claim (unix seconds). A token whose payload cannot be read is still cached,
/// but only for the conservative default window.
pub(super) fn token_expiry(token: &str, now: i64) -> i64 {
    let default = now + LLM_TOKEN_TTL_SECS;
    let mut parts = token.split('.');
    let (Some(_), Some(segment)) = (parts.next(), parts.next()) else {
        return default;
    };
    let Some(payload) = decode_segment(segment) else {
        return default;
    };
    let exp = serde_json::from_slice::<Value>(&payload)
        .ok()
        .and_then(|claims| claims.get("exp").and_then(Value::as_i64))
        .filter(|exp| *exp != 0);
    match exp {
        None => default,
        Some(exp) if exp <= now + LLM_TOKEN_SKEW_SECS => now + LLM_TOKEN_SKEW_SECS,
        Some(exp) => exp,
    }
}

/// Accepts both the unpadded base64url Zed issues and a padded variant (the desktop client has
/// shipped both).
fn decode_segment(segment: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(segment)
        .or_else(|_| URL_SAFE.decode(segment))
        .ok()
}
