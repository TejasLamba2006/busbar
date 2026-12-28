use std::{collections::HashMap, time::Duration};

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{
    qoder_cosy::QoderCosyCreds,
    qoder_endpoints::{self, Region},
};

/// Go `qoderCatalogTimeout`: bounds one catalogue fetch, a PAT exchange or a queue poll.
pub(crate) const CATALOG_TIMEOUT: Duration = Duration::from_secs(30);
/// Go `qoderMaxCatalogBytes`.
pub(crate) const MAX_CATALOG_BYTES: usize = 2 << 20;

/// What a Qoder step can fail with. `Upstream` is Go's `*proxy.UpstreamError`: the status the
/// caller maps onto its fallback loop, with an OpenAI-shaped body.
#[derive(Debug)]
pub(crate) enum QoderError {
    Upstream { status: u16, body: String },
    BadRequest(String),
    Other(String),
}

impl std::fmt::Display for QoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Upstream { status, body } => write!(f, "upstream {status}: {body}"),
            Self::BadRequest(message) | Self::Other(message) => f.write_str(message),
        }
    }
}

impl From<QoderError> for busbar_core::Error {
    fn from(error: QoderError) -> Self {
        match error {
            QoderError::Upstream { status, body } => Self::Upstream { status, body },
            QoderError::BadRequest(message) => Self::BadRequest(message),
            QoderError::Other(message) => Self::Transport(message),
        }
    }
}

/// Go `qoderErrorBody`: wraps an upstream message in the OpenAI error envelope the gateway speaks.
pub(crate) fn error_body(message: &str, status: u16) -> String {
    json!({"error":{"message":message,"type":"upstream_error","code":status}}).to_string()
}

pub(crate) fn upstream_error(status: u16, message: &str) -> QoderError {
    QoderError::Upstream {
        status,
        body: error_body(message, status),
    }
}

/// Go `QoderDoer`: one outbound request answered with its status and a truncated body. The
/// dashboard probes and chat share the credential exchange through it.
#[async_trait]
pub(crate) trait Doer: Send + Sync {
    async fn send(
        &self,
        method: &str,
        url: &str,
        headers: &HashMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<(u16, Vec<u8>), String>;
}

/// The proxied client chat uses. `origin` redirects every request's scheme/host to a test
/// target (Go tests do the same with a rewriting transport).
pub(crate) struct ClientDoer {
    pub client: crate::relay::EgressClient,
    pub origin: Option<String>,
}

#[async_trait]
impl Doer for ClientDoer {
    async fn send(
        &self,
        method: &str,
        url: &str,
        headers: &HashMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<(u16, Vec<u8>), String> {
        let url = match &self.origin {
            Some(origin) => {
                let parsed = url::Url::parse(url).map_err(|error| error.to_string())?;
                let target = url::Url::parse(origin).map_err(|error| error.to_string())?;
                let mut rewritten = parsed.clone();
                rewritten
                    .set_scheme(target.scheme())
                    .map_err(|()| "invalid scheme".to_owned())?;
                rewritten
                    .set_host(target.host_str())
                    .map_err(|error| error.to_string())?;
                rewritten
                    .set_port(target.port())
                    .map_err(|()| "invalid port".to_owned())?;
                rewritten.to_string()
            }
            None => url.to_owned(),
        };
        let method =
            reqwest::Method::from_bytes(method.as_bytes()).map_err(|error| error.to_string())?;
        let mut request = self.client.request(method, &url).timeout(CATALOG_TIMEOUT);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(body) = body {
            request = request.body(body.to_vec());
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(|error| error.to_string())?;
        let cap = bytes.len().min(MAX_CATALOG_BYTES);
        Ok((status, bytes[..cap].to_vec()))
    }
}

/// Go `qoderTruncate`.
pub(crate) fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// Go `IsQoderPAT`.
pub(crate) fn is_pat(token: &str) -> bool {
    token.trim().starts_with("pt-")
}

/// Go `ExchangeQoderJobToken`: trades a Personal Access Token for a short-lived job token.
pub(crate) async fn exchange_job_token(
    doer: &dyn Doer,
    exchange_url: &str,
    pat: &str,
) -> Result<String, String> {
    let payload = json!({"personal_token": pat}).to_string();
    let headers = HashMap::from([
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("Accept".to_owned(), "application/json".to_owned()),
        ("User-Agent".to_owned(), "qodercli/1.0.0".to_owned()),
        ("Cosy-Version".to_owned(), "1.0.0".to_owned()),
        ("Cosy-ClientType".to_owned(), "5".to_owned()),
    ]);
    let (status, body) = doer
        .send("POST", exchange_url, &headers, Some(payload.as_bytes()))
        .await
        .map_err(|error| format!("qoder PAT exchange failed: {error}"))?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "qoder PAT exchange failed: {status} {}",
            truncate(&String::from_utf8_lossy(&body), 200)
        ));
    }
    let parsed: Value = serde_json::from_slice(&body)
        .map_err(|_| "qoder PAT exchange returned non-JSON".to_owned())?;
    parsed
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "qoder PAT exchange returned no job token".to_owned())
}

/// Go `FetchQoderUserID`: best-effort, empty on any failure.
pub(crate) async fn fetch_user_id(doer: &dyn Doer, userinfo_url: &str, job_token: &str) -> String {
    let headers = HashMap::from([
        ("Authorization".to_owned(), format!("Bearer {job_token}")),
        ("Accept".to_owned(), "application/json".to_owned()),
        ("User-Agent".to_owned(), "qodercli/1.0.0".to_owned()),
    ]);
    let Ok((status, body)) = doer.send("GET", userinfo_url, &headers, None).await else {
        return String::new();
    };
    if !(200..300).contains(&status) {
        return String::new();
    }
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        return String::new();
    };
    ["id", "userId", "user_id"]
        .iter()
        .filter_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .find(|candidate| !candidate.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Go `qoderRejectMissingIdentity`: the two credential problems upstream answers with a clean 401.
pub(crate) fn reject_missing_identity(creds: &QoderCosyCreds) -> Result<(), QoderError> {
    if creds.user_id.is_empty() {
        return Err(upstream_error(
            401,
            "qoder credential is missing userId; reconnect the account",
        ));
    }
    if creds.auth_token.is_empty() {
        return Err(upstream_error(
            401,
            "qoder credential is missing accessToken; reconnect the account",
        ));
    }
    Ok(())
}

/// Go `qoderResolveCredential`: a PAT cannot sign COSY requests, so chat exchanges it first.
/// Device (`dt-`) and job (`jt-`) tokens pass through unchanged.
pub(crate) async fn resolve(
    doer: &dyn Doer,
    mut creds: QoderCosyCreds,
    region: Region,
) -> Result<QoderCosyCreds, QoderError> {
    if !is_pat(&creds.auth_token) {
        return Ok(creds);
    }
    let endpoints = qoder_endpoints::endpoints_for(qoder_endpoints::provider_id_for_region(region));
    let token = exchange_job_token(doer, endpoints.job_token_exchange_url, &creds.auth_token)
        .await
        .map_err(|error| upstream_error(401, &error))?;
    creds.auth_token = token;
    if creds.user_id.is_empty() {
        creds.user_id = fetch_user_id(doer, endpoints.user_info_url, &creds.auth_token).await;
    }
    Ok(creds)
}
