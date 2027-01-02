//! OAuth refresh helpers shared by every provider with a token endpoint.
//! Port of `internal/providers/oauth.go` and `oauth_status.go`.

use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

/// Cap on a token-endpoint response body read into memory.
const MAX_REFRESH_BODY_BYTES: usize = 1 << 20;
/// Longest rejection body kept: a token endpoint can echo the submitted grant.
const MAX_ERROR_BODY_BYTES: usize = 200;
const REFRESH_TIMEOUT: Duration = Duration::from_secs(15);

/// Lead a provider with no explicit window falls back to (upstream
/// `TOKEN_EXPIRY_BUFFER_MS`).
pub const TOKEN_REFRESH_LEAD: Duration = Duration::from_secs(5 * 60);

/// OAuth app credentials for token refresh.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OAuthClientConfig {
    pub client_id: String,
    pub client_secret: String,
    pub token_url: String,
}

impl OAuthClientConfig {
    /// URL-encoded form body of a refresh-token grant.
    pub fn build_refresh_payload(&self, refresh_token: &str) -> String {
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", &self.client_id)
            .append_pair("client_secret", &self.client_secret)
            .append_pair("refresh_token", refresh_token)
            .append_pair("grant_type", "refresh_token")
            .finish()
    }
}

/// Persisted OAuth fields inside a connection's data blob.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OAuthConnectionData {
    pub access_token: String,
    pub refresh_token: String,
    /// RFC 3339 timestamp; empty means unknown / non-expiring.
    pub expires_at: String,
    pub project_id: String,
}

impl OAuthConnectionData {
    /// Extracts the OAuth fields from a connection data object.
    pub fn parse(data: &Value) -> Option<Self> {
        let object = data.as_object()?;
        let field = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Some(Self {
            access_token: field("accessToken"),
            refresh_token: field("refreshToken"),
            expires_at: field("expiresAt"),
            project_id: field("projectId"),
        })
    }

    /// True when the token is expired or expires within 60 seconds. An
    /// unparseable timestamp counts as expired.
    pub fn is_expired(&self) -> bool {
        if self.expires_at.is_empty() {
            return false;
        }
        match chrono::DateTime::parse_from_rfc3339(&self.expires_at) {
            Ok(expiry) => chrono::Utc::now() > expiry - chrono::Duration::seconds(60),
            Err(_) => true,
        }
    }
}

/// JSON answer of a token refresh endpoint.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
pub struct OAuthTokenResponse {
    #[serde(default)]
    pub access_token: String,
    /// Empty when the provider kept the old one.
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires_in: i64,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub token_type: String,
}

impl OAuthTokenResponse {
    /// Parses a refresh response, rejecting an empty access token.
    pub fn parse(body: &[u8]) -> Result<Self, RefreshError> {
        let response: Self = serde_json::from_slice(body)
            .map_err(|error| RefreshError::Parse(format!("parse OAuth response: {error}")))?;
        if response.access_token.is_empty() {
            return Err(RefreshError::Parse(
                "empty access token in OAuth response".into(),
            ));
        }
        Ok(response)
    }

    /// Partial connection data to persist after a successful refresh.
    pub fn build_connection_update(&self) -> Value {
        let expires = chrono::Utc::now() + chrono::Duration::seconds(self.expires_in);
        json!({
            "accessToken": self.access_token,
            "expiresAt": expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        })
    }
}

/// HTTP status a token endpoint rejected a refresh with. Keeping the status
/// typed is what lets the router tell a revoked grant from an endpoint blip.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub struct OAuthRefreshError {
    pub status: u16,
    /// Already truncated to [`MAX_ERROR_BODY_BYTES`].
    pub body: String,
}

impl std::fmt::Display for OAuthRefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.body.is_empty() {
            write!(f, "token refresh rejected with status {}", self.status)
        } else {
            write!(
                f,
                "token refresh rejected with status {}: {}",
                self.status, self.body
            )
        }
    }
}

/// Failure of a refresh attempt.
#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    /// The token endpoint answered with a non-200 status.
    #[error("{0}")]
    Rejected(#[from] OAuthRefreshError),
    /// The request never produced a response (dial, timeout, read).
    #[error("OAuth refresh POST: {0}")]
    Transport(String),
    /// The response body was not a usable token response.
    #[error("{0}")]
    Parse(String),
}

/// True for a refresh the provider rejected with 401: the grant is gone and
/// only a re-login fixes it. Every other failure proves nothing about the
/// credential and is left to the caller's normal handling.
pub fn is_refresh_unauthorized(error: &RefreshError) -> bool {
    matches!(error, RefreshError::Rejected(rejected) if rejected.status == 401)
}

/// Widens [`is_refresh_unauthorized`] to the 400 shapes upstream also treats as
/// terminal (xAI answers a revoked refresh token with 400 `invalid_grant`).
pub fn is_refresh_grant_dead(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(source) = current {
        if let Some(refresh_error) = source.downcast_ref::<RefreshError>() {
            if is_refresh_unauthorized(refresh_error) {
                return true;
            }
            if let RefreshError::Rejected(rejected) = refresh_error
                && rejected.status == 400
            {
                let body = rejected.body.to_lowercase();
                if [
                    "invalid_grant",
                    "invalid_request",
                    "refresh_token_reused",
                    "unrecoverable_refresh_error",
                ]
                .iter()
                .any(|marker| body.contains(marker))
                {
                    return true;
                }
            }
        }
        current = source.source();
    }
    false
}

/// How long before expiry a provider's connection is refreshed.
pub fn refresh_lead(provider: &str) -> Duration {
    let minutes = |m: u64| Duration::from_secs(m * 60);
    match crate::registry::resolve_alias(provider) {
        "antigravity" | "grok-cli" | "kimi" | "kimi-coding" => minutes(5),
        "claude" => minutes(4 * 60),
        "codex" | "minimax-code" | "minimax-code-global" => minutes(10),
        "iflow" => minutes(24 * 60),
        _ => TOKEN_REFRESH_LEAD,
    }
}

fn env_or(key: &str, fallback: &str) -> String {
    match std::env::var(key) {
        Ok(value) if !value.is_empty() => value,
        _ => fallback.to_owned(),
    }
}

/// OAuth client configuration for token refresh, with secrets overridable via
/// environment variables.
pub fn known_oauth_config(provider: &str) -> Option<OAuthClientConfig> {
    const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
    const ANTIGRAVITY_ID: &str =
        "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
    const ANTIGRAVITY_SECRET: &str = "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";
    const CLINE_TOKEN: &str = "https://api.cline.bot/api/v1/auth/refresh";
    const CODEBUDDY_TOKEN: &str = "https://copilot.tencent.com/v2/plugin/auth/token/refresh";
    const QODER_CN_TOKEN: &str = "https://gateway.qoder.com.cn/algo/api/v3/user/refresh_token";
    // (client id env, default id, client secret env, default secret, token url)
    let row: (&str, &str, &str, &str, &str) = match provider {
        "antigravity" | "agy-acp" => (
            "ANTIGRAVITY_OAUTH_CLIENT_ID",
            ANTIGRAVITY_ID,
            "ANTIGRAVITY_OAUTH_CLIENT_SECRET",
            ANTIGRAVITY_SECRET,
            GOOGLE_TOKEN,
        ),
        "xai" => (
            "XAI_OAUTH_CLIENT_ID",
            "b1a00492-073a-47ea-816f-4c329264a828",
            "XAI_OAUTH_CLIENT_SECRET",
            "",
            "https://auth.x.ai/oauth2/token",
        ),
        "codex" => (
            "CODEX_OAUTH_CLIENT_ID",
            "app_EMoamEEZ73f0CkXaXp7hrann",
            "CODEX_OAUTH_CLIENT_SECRET",
            "",
            "https://auth.openai.com/oauth/token",
        ),
        "github" => (
            "GITHUB_OAUTH_CLIENT_ID",
            "Iv1.b507a08c87ecfe98",
            "GITHUB_OAUTH_CLIENT_SECRET",
            "",
            "https://github.com/login/oauth/access_token",
        ),
        "iflow" => (
            "IFLOW_OAUTH_CLIENT_ID",
            "10009311001",
            "IFLOW_OAUTH_CLIENT_SECRET",
            "4Z3YjXycVsQvyGF1etiNlIBB4RsqSDtW",
            "https://iflow.cn/oauth/token",
        ),
        "gemini-cli" => (
            "GEMINI_CLI_OAUTH_CLIENT_ID",
            "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com",
            "GEMINI_CLI_OAUTH_CLIENT_SECRET",
            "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",
            GOOGLE_TOKEN,
        ),
        "kimi-coding" => (
            "KIMI_CODING_OAUTH_CLIENT_ID",
            "",
            "KIMI_CODING_OAUTH_CLIENT_SECRET",
            "",
            "https://auth.kimi.com/api/oauth/token",
        ),
        "qoder" => (
            "QODER_OAUTH_CLIENT_ID",
            "",
            "QODER_OAUTH_CLIENT_SECRET",
            "",
            "https://center.qoder.sh/algo/api/v3/user/refresh_token",
        ),
        "qoder-cn" => (
            "QODER_CN_OAUTH_CLIENT_ID",
            "",
            "QODER_CN_OAUTH_CLIENT_SECRET",
            "",
            QODER_CN_TOKEN,
        ),
        "qoder-team" => (
            "QODER_TEAM_OAUTH_CLIENT_ID",
            "",
            "QODER_TEAM_OAUTH_CLIENT_SECRET",
            "",
            QODER_CN_TOKEN,
        ),
        "codebuddy-cn" => (
            "CODEBUDDY_CN_OAUTH_CLIENT_ID",
            "",
            "CODEBUDDY_CN_OAUTH_CLIENT_SECRET",
            "",
            CODEBUDDY_TOKEN,
        ),
        "codebuddy-intl" => (
            "CODEBUDDY_INTL_OAUTH_CLIENT_ID",
            "",
            "CODEBUDDY_INTL_OAUTH_CLIENT_SECRET",
            "",
            CODEBUDDY_TOKEN,
        ),
        "cline" | "clinepass" => (
            "CLINE_OAUTH_CLIENT_ID",
            "",
            "CLINE_OAUTH_CLIENT_SECRET",
            "",
            CLINE_TOKEN,
        ),
        "google-ai-plan" => (
            "GOOGLE_AI_PLAN_OAUTH_CLIENT_ID",
            "",
            "GOOGLE_AI_PLAN_OAUTH_CLIENT_SECRET",
            "",
            GOOGLE_TOKEN,
        ),
        _ => return None,
    };
    Some(OAuthClientConfig {
        client_id: env_or(row.0, row.1),
        client_secret: env_or(row.2, row.3),
        token_url: row.4.to_owned(),
    })
}

/// Client used by [`refresh_token`]: 15 second total timeout.
pub fn refresh_client() -> Result<reqwest::Client, RefreshError> {
    reqwest::Client::builder()
        .timeout(REFRESH_TIMEOUT)
        .build()
        .map_err(|error| RefreshError::Transport(error.to_string()))
}

/// Performs an OAuth token refresh. Dropping the returned future cancels the
/// in-flight request.
pub async fn refresh_token(
    config: &OAuthClientConfig,
    refresh_token: &str,
) -> Result<OAuthTokenResponse, RefreshError> {
    refresh_token_with_client(&refresh_client()?, config, refresh_token).await
}

/// Like [`refresh_token`] against a caller-supplied HTTP client.
pub async fn refresh_token_with_client(
    client: &reqwest::Client,
    config: &OAuthClientConfig,
    refresh_token: &str,
) -> Result<OAuthTokenResponse, RefreshError> {
    let transport = |error: reqwest::Error| RefreshError::Transport(error.to_string());
    let mut response = client
        .post(&config.token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(config.build_refresh_payload(refresh_token))
        .send()
        .await
        .map_err(transport)?;
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| RefreshError::Transport(format!("read OAuth response: {error}")))?
    {
        let room = MAX_REFRESH_BODY_BYTES - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if body.len() >= MAX_REFRESH_BODY_BYTES {
            break;
        }
    }
    if status.as_u16() != 200 {
        let text = String::from_utf8_lossy(&body);
        let mut end = text.len().min(MAX_ERROR_BODY_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        return Err(OAuthRefreshError {
            status: status.as_u16(),
            body: text[..end].to_owned(),
        }
        .into());
    }
    OAuthTokenResponse::parse(&body)
}

#[cfg(test)]
mod ports_lp_dash_c {
    use super::*;

    // go: internal/handlers/dashboard/usage_refresh_noise_test.go::TestIsRefreshGrantDead
    #[test]
    fn refresh_grant_dead_classifies_terminal_failures() {
        for (error, expected) in [
            (RefreshError::Rejected(OAuthRefreshError { status: 401, body: String::new() }), true),
            (RefreshError::Rejected(OAuthRefreshError { status: 400, body: r#"{"error":"invalid_grant","error_description":"Invalid or unknown refresh token"}"#.into() }), true),
            (RefreshError::Rejected(OAuthRefreshError { status: 400, body: r#"{"error":"refresh_token_reused"}"#.into() }), true),
            (RefreshError::Rejected(OAuthRefreshError { status: 400, body: r#"{"error":"unsupported_grant_type"}"#.into() }), false),
            (RefreshError::Rejected(OAuthRefreshError { status: 500, body: "upstream down".into() }), false),
            (RefreshError::Transport("POST: dial tcp: timeout".into()), false),
        ] {
            assert_eq!(is_refresh_grant_dead(&error), expected, "{error}");
        }
    }

    // go: internal/handlers/dashboard/usage_refresh_noise_test.go::TestIsRefreshGrantDead_SurvivesWrapping
    #[test]
    fn refresh_grant_dead_classification_survives_wrapping() {
        #[derive(Debug, thiserror::Error)]
        #[error("refresh {provider} credentials: {source}")]
        struct Wrapped<'a> {
            provider: &'a str,
            #[source]
            source: RefreshError,
        }

        let wrapped = Wrapped {
            provider: "grok-cli",
            source: RefreshError::Rejected(OAuthRefreshError {
                status: 400,
                body: r#"{"error":"invalid_grant"}"#.into(),
            }),
        };
        assert!(is_refresh_grant_dead(&wrapped));
        assert!(wrapped.to_string().contains("invalid_grant"));
    }
}
