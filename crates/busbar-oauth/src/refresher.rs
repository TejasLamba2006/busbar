use crate::{custom, dedup::REFRESHES};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
use busbar_core::Error;
use busbar_db::{Db, settings};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};
use uuid::Uuid;

const MAX_BODY: usize = 1 << 20;
const LEASE_SCOPE: &str = "oauth-refresh";
const NOUS_AGENT_KEY_URL: &str = "https://portal.nousresearch.com/api/oauth/agent-key";

#[derive(Clone)]
pub struct OauthRefresher {
    http: reqwest::Client,
    db: Option<Db>,
    endpoints: HashMap<String, String>,
}

impl OauthRefresher {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            db: None,
            endpoints: HashMap::new(),
        }
    }

    pub fn with_db(mut self, db: Db) -> Self {
        self.db = Some(db);
        self
    }

    /// Override a vendor endpoint for local integration tests.
    pub fn with_endpoint(
        mut self,
        provider: impl Into<String>,
        endpoint: impl Into<String>,
    ) -> Self {
        self.endpoints.insert(provider.into(), endpoint.into());
        self
    }

    #[cfg(test)]
    pub(crate) fn resolve_config(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
    ) -> Result<(String, Option<String>, Option<String>), Error> {
        self.config(provider, connection)
            .map(|(url, _, client_id, client_secret)| (url, client_id, client_secret))
    }

    async fn refresh_inner(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, Error> {
        if provider == "cursor" {
            let endpoint = self
                .endpoints
                .get(provider)
                .map(String::as_str)
                .unwrap_or("https://api2.cursor.sh/oauth/token");
            return super::cursor_session::refresh(&self.http, endpoint, connection).await;
        }
        if provider == "google-ai-plan" {
            return super::google_ai_plan::refresh(
                &self.http,
                self.endpoints.get(provider).map(String::as_str),
                connection,
            )
            .await;
        }
        let refresh_token = string(connection, "refreshToken")
            .ok_or_else(|| Error::BadRequest("refresh_token is required".into()))?;
        if provider == "perch" {
            return custom::perch(&self.http, connection, refresh_token).await;
        }
        let (endpoint, encoding, client_id, client_secret) = self.config(provider, connection)?;
        let url = self.endpoint(provider, &endpoint);
        match provider {
            "agentastic" => return custom::agentastic(&self.http, &url, refresh_token).await,
            "autoclaw" => return custom::autoclaw(&self.http, &url, connection, refresh_token).await,
            "kiro" => {
                let resolve = |default: &str| self.endpoint(provider, default);
                return custom::kiro(&self.http, &resolve, connection, refresh_token).await;
            }
            "chatgpt" => return custom::chatgpt(&self.http, &url, connection, refresh_token).await,
            "cline" | "clinepass" => {
                return custom::cline(&self.http, &url, provider, refresh_token).await;
            }
            "workbuddy" => return custom::workbuddy(&self.http, &url, refresh_token).await,
            "nous" => {
                let agent_key = self.endpoints.get(provider).map_or_else(
                    || crate::endpoint::endpoint(NOUS_AGENT_KEY_URL).into_owned(),
                    |token_url| format!("{}/agent-key", token_url.trim_end_matches("/token")),
                );
                return custom::nous(&self.http, &url, &agent_key, refresh_token).await;
            }
            "opencode-go" | "opencode-zen" => {
                return custom::opencode_console(&self.http, &url, refresh_token).await;
            }
            "minimax-code" | "minimax-code-global" => {
                return custom::minimax_code(&self.http, &url, provider, refresh_token).await;
            }
            _ => {}
        }
        let mut request = self.http.post(&url);
        if encoding == Encoding::Json {
            let mut body = json!({"grant_type": "refresh_token", "refresh_token": refresh_token});
            if provider == "zcode" {
                body["provider"] = json!("zai");
            }
            if let Some(client_id) = client_id.as_ref() {
                body["client_id"] = json!(client_id);
            }
            request = request.json(&body);
        } else {
            let mut fields = vec![
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
            ];
            if let Some(client_id) = client_id.as_deref() {
                fields.push(("client_id", client_id));
            }
            if let Some(client_secret) = client_secret.as_deref() {
                fields.push(("client_secret", client_secret));
            }
            request = request
                .header("content-type", "application/x-www-form-urlencoded")
                .body(form_body(&fields));
        }
        let mut response = request
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|err| Error::Transport(format!("{provider} refresh: {err}")))?;
        let status = response.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| Error::Transport(format!("{provider} refresh response: {err}")))?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_BODY {
                return Err(Error::Upstream {
                    status: status.as_u16(),
                    body: "OAuth response exceeds 1 MiB".into(),
                });
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            return Err(Error::Upstream {
                status: status.as_u16(),
                body: safe_error_body(&bytes, &[refresh_token, client_secret.as_deref().unwrap_or_default()]),
            });
        }
        let wire: Value = serde_json::from_slice(&bytes)?;
        if provider == "zcode" {
            let token = wire
                .pointer("/data/token")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let data = wire
                .pointer("/data/zai")
                .or_else(|| wire.pointer("/data/bigmodel"));
            let new_access = data
                .and_then(|d| d.get("access_token"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let new_refresh = data
                .and_then(|d| d.get("refresh_token"))
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .unwrap_or(refresh_token)
                .to_owned();
            if token.is_empty() {
                return Err(Error::Upstream {
                    status: 502,
                    body: "ZCode refresh response missing plan JWT".into(),
                });
            }
            let mut extra = Map::new();
            if !new_access.is_empty() {
                extra.insert("apiKey".into(), json!(new_access));
            }
            return Ok(RefreshedToken {
                access_token: token,
                refresh_token: Some(new_refresh),
                expires_at: None,
                extra,
            });
        }
        let (access, rotated, expires, scope, extras) = parse_oauth(&wire)?;
        if access.is_empty() {
            return Err(Error::Upstream {
                status: 502,
                body: format!("{provider} refresh returned no access token"),
            });
        }
        let expires_at = (expires > 0).then(|| Utc::now().timestamp().saturating_add(expires));
        let mut extra = extras;
        if let Some(scope) = scope {
            extra.insert("scope".into(), json!(scope));
        }
        Ok(RefreshedToken {
            access_token: access,
            refresh_token: Some(if rotated.is_empty() {
                refresh_token.to_owned()
            } else {
                rotated
            }),
            expires_at,
            extra,
        })
    }

    fn config(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
    ) -> Result<(String, Encoding, Option<String>, Option<String>), Error> {
        let provider_data = connection
            .get("providerSpecificData")
            .and_then(Value::as_object);
        let ps = |key: &str| {
            provider_data
                .and_then(|data| data.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let client_id = ps("clientId")
            .or_else(|| env_client_id(provider))
            .or_else(|| default_client_id(provider));
        let client_secret = ps("clientSecret")
            .or_else(|| env_client_secret(provider))
            .or_else(|| default_client_secret(provider));
        let custom = self.endpoints.get(provider).cloned();
        let (url, encoding) = match provider {
            "agentastic" => (busbar_providers::agentastic::REFRESH_URL, Encoding::Json),
            "claude" => ("https://api.anthropic.com/v1/oauth/token", Encoding::Json),
            "cline" | "clinepass" => ("https://api.cline.bot/api/v1/auth/refresh", Encoding::Json),
            "cursor" => ("https://api2.cursor.sh/oauth/token", Encoding::Form),
            "chatgpt" => (
                "https://auth.openai.com/api/accounts/oauth/token",
                Encoding::Form,
            ),
            "grok-cli" | "xai" => ("https://auth.x.ai/oauth2/token", Encoding::Form),
            "kiro" => (
                "https://prod.us-east-1.auth.desktop.kiro.dev/refreshToken",
                Encoding::Json,
            ),
            "google-ai-plan" | "antigravity" | "agy-acp" | "gemini-cli" => {
                ("https://oauth2.googleapis.com/token", Encoding::Form)
            }
            "minimax-code" => ("https://account.minimax.cn/oauth2/token", Encoding::Form),
            "minimax-code-global" => ("https://account.minimax.io/oauth2/token", Encoding::Form),
            "autoclaw" => ("https://autoglm-api.autoglm.ai", Encoding::Json),
            "workbuddy" => (
                "https://www.workbuddy.ai/v2/plugin/auth/token/refresh",
                Encoding::Json,
            ),
            "opencode-go" | "opencode-zen" => (
                "https://opencode.ai/console/auth/device/token",
                Encoding::Json,
            ),
            "nous" => (
                "https://portal.nousresearch.com/api/oauth/token",
                Encoding::Form,
            ),
            "zcode" => ("https://zcode.z.ai/api/v1/oauth/token", Encoding::Json),
            "codex" => ("https://auth.openai.com/oauth/token", Encoding::Form),
            "github" => (
                "https://github.com/login/oauth/access_token",
                Encoding::Form,
            ),
            "iflow" => ("https://iflow.cn/oauth/token", Encoding::Form),
            "kimi" | "kimi-coding" => ("https://auth.kimi.com/api/oauth/token", Encoding::Form),
            "qoder" => (
                "https://center.qoder.sh/algo/api/v3/user/refresh_token",
                Encoding::Json,
            ),
            "qoder-cn" | "qoder-team" => (
                "https://gateway.qoder.com.cn/algo/api/v3/user/refresh_token",
                Encoding::Json,
            ),
            "codebuddy-cn" | "codebuddy-intl" => (
                "https://copilot.tencent.com/v2/plugin/auth/token/refresh",
                Encoding::Json,
            ),
            _ => {
                return Err(Error::Internal(format!(
                    "no OAuth refresher for: {provider}"
                )));
            }
        };
        Ok((
            custom.unwrap_or_else(|| url.into()),
            encoding,
            client_id,
            client_secret,
        ))
    }

    /// The URL to dial for `provider`: its override, else `fallback` (the vendor's own URL, which
    /// a test may remap to a loopback mock).
    fn endpoint(&self, provider: &str, fallback: &str) -> String {
        self.endpoints
            .get(provider)
            .cloned()
            .unwrap_or_else(|| crate::endpoint::endpoint(fallback).into_owned())
    }

    /// The exchange itself, shared with callers that hold the same spent refresh token (Go
    /// `DedupRefresh`), under the cross-process lease when a database is configured.
    async fn refresh_deduped(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
        force: bool,
    ) -> Result<RefreshedToken, Error> {
        let token = string(connection, "refreshToken")
            .ok_or_else(|| Error::BadRequest("refresh_token is required".into()))?;
        REFRESHES
            .run(provider, token, force, self.refresh_leased(provider, connection, token))
            .await
    }

    async fn refresh_leased(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
        token: &str,
    ) -> Result<RefreshedToken, Error> {
        let Some(db) = &self.db else {
            return self.refresh_inner(provider, connection).await;
        };
        let key = settings::lease_key(&[provider, token]);
        let owner = Uuid::new_v4().to_string();
        let acquired =
            settings::acquire_lease(db, LEASE_SCOPE, &key, &owner, Duration::from_secs(90))
                .map_err(|err| Error::Db(err.to_string()))?;
        if !acquired {
            return Err(Error::Conflict("OAuth refresh already in progress".into()));
        }
        let result = self.refresh_inner(provider, connection).await;
        // A rotated token is spent: its lease is left to lapse, so another process cannot exchange
        // it again while this one is still saving the new pair.
        let rotated = matches!(&result, Ok(fresh)
            if fresh.refresh_token.as_deref().is_some_and(|new| !new.is_empty() && new != token));
        if rotated {
            return result;
        }
        let released = settings::release_lease(db, LEASE_SCOPE, &key, &owner);
        match (result, released) {
            (Ok(token), Ok(())) => Ok(token),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(Error::Db(error.to_string())),
        }
    }
}

#[async_trait]
impl TokenRefresher for OauthRefresher {
    async fn refresh(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, Error> {
        self.refresh_deduped(provider, connection, false).await
    }

    async fn refresh_forced(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, Error> {
        self.refresh_deduped(provider, connection, true).await
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Form,
    Json,
}

#[derive(Deserialize)]
struct OAuthWire {
    #[serde(default, alias = "accessToken")]
    access_token: String,
    #[serde(default, alias = "refreshToken")]
    refresh_token: String,
    #[serde(default, alias = "expiresIn")]
    expires_in: i64,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default, alias = "projectId")]
    project_id: Option<String>,
    #[serde(default, alias = "apiKey")]
    api_key: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    data: Option<Value>,
    #[serde(default)]
    _error: Option<String>,
    #[serde(default, alias = "org_id")]
    org_id: Option<String>,
}

#[allow(clippy::type_complexity, reason = "wire parser retains the established shared refresh tuple")]
fn parse_oauth(value: &Value) -> Result<(String, String, i64, Option<String>, Map<String, Value>), Error> {
    let wire: OAuthWire = serde_json::from_value(value.clone())?;
    let mut extra = Map::new();
    if let Some(project_id) = wire.project_id {
        extra.insert("projectId".into(), json!(project_id));
    }
    if let Some(api_key) = wire.api_key {
        extra.insert("apiKey".into(), json!(api_key));
    }
    let mut access = wire.access_token;
    let mut refresh = wire.refresh_token;
    let mut expires = wire.expires_in;
    if access.is_empty() {
        access = wire.token.unwrap_or_default();
        if let Some(data) = wire.data.as_ref().and_then(Value::as_object) {
            access = data
                .get("token")
                .or_else(|| data.get("access_token"))
                .and_then(Value::as_str)
                .unwrap_or(&access)
                .to_owned();
            refresh = data
                .get("refresh_token")
                .or_else(|| data.get("refreshToken"))
                .and_then(Value::as_str)
                .unwrap_or(&refresh)
                .to_owned();
            expires = data
                .get("expires_in")
                .or_else(|| data.get("expiresIn"))
                .and_then(Value::as_i64)
                .unwrap_or(expires);
            if let Some(value) = data.get("access_token") {
                extra.insert("accessToken".into(), value.clone());
            }
        }
    }
    if let Some(org) = wire.org_id {
        extra.insert("orgId".into(), json!(org));
    }
    if let Some(Value::Object(data)) = wire.data {
        let mut provider_data = Map::new();
        if let Some(value) = data.get("profileArn") {
            provider_data.insert("profileArn".into(), value.clone());
        }
        if !provider_data.is_empty() {
            extra.insert("providerSpecificData".into(), Value::Object(provider_data));
        }
    }
    Ok((access, refresh, expires, wire.scope, extra))
}

/// An upstream error body for an error message: the refresh token and client secret it may echo
/// are redacted and the rest is capped at 200 bytes (Go `truncateBody`).
pub(crate) fn safe_error_body(bytes: &[u8], secrets: &[&str]) -> String {
    let body = String::from_utf8_lossy(bytes);
    let mut redacted = body.into_owned();
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        redacted = redacted.replace(secret, "[redacted]");
    }
    let mut end = redacted.len().min(200);
    while !redacted.is_char_boundary(end) {
        end -= 1;
    }
    redacted.truncate(end);
    redacted
}

fn form_body(fields: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().copied())
        .finish()
}

fn string<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn default_client_id(provider: &str) -> Option<String> {
    match provider {
        "antigravity" | "agy-acp" => {
            Some("1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com".into())
        }
        "gemini-cli" => {
            Some("681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com".into())
        }
        "claude" => Some("9d1c250a-e61b-44d9-88ed-5944d1962f5e".into()),
        "codex" => Some("app_EMoamEEZ73f0CkXaXp7hrann".into()),
        "grok-cli" | "xai" => Some("b1a00492-073a-47ea-816f-4c329264a828".into()),
        "kimi" | "kimi-coding" => Some("17e5f671-d194-4dfb-9706-5516cb48c098".into()),
        "github" => Some("Iv1.b507a08c87ecfe98".into()),
        "iflow" => Some("10009311001".into()),
        _ => None,
    }
}

fn default_client_secret(provider: &str) -> Option<String> {
    match provider {
        "antigravity" | "agy-acp" => Some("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".into()),
        "gemini-cli" => Some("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".into()),
        "iflow" => Some("4Z3YjXycVsQvyGF1etiNlIBB4RsqSDtW".into()),
        _ => None,
    }
}

fn env_client_id(provider: &str) -> Option<String> {
    let key = match provider {
        "antigravity" | "agy-acp" => "ANTIGRAVITY_OAUTH_CLIENT_ID",
        "gemini-cli" => "GEMINI_CLI_OAUTH_CLIENT_ID",
        "codex" => "CODEX_OAUTH_CLIENT_ID",
        "github" => "GITHUB_OAUTH_CLIENT_ID",
        "iflow" => "IFLOW_OAUTH_CLIENT_ID",
        "kimi" | "kimi-coding" => "KIMI_CODING_OAUTH_CLIENT_ID",
        "qoder" => "QODER_OAUTH_CLIENT_ID",
        "qoder-cn" => "QODER_CN_OAUTH_CLIENT_ID",
        "qoder-team" => "QODER_TEAM_OAUTH_CLIENT_ID",
        "codebuddy-cn" => "CODEBUDDY_CN_OAUTH_CLIENT_ID",
        "codebuddy-intl" => "CODEBUDDY_INTL_OAUTH_CLIENT_ID",
        "cline" | "clinepass" => "CLINE_OAUTH_CLIENT_ID",
        "google-ai-plan" => "GOOGLE_AI_PLAN_OAUTH_CLIENT_ID",
        "xai" => "XAI_OAUTH_CLIENT_ID",
        _ => return None,
    };
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

fn env_client_secret(provider: &str) -> Option<String> {
    let key = match provider {
        "antigravity" | "agy-acp" => "ANTIGRAVITY_OAUTH_CLIENT_SECRET",
        "gemini-cli" => "GEMINI_CLI_OAUTH_CLIENT_SECRET",
        "codex" => "CODEX_OAUTH_CLIENT_SECRET",
        "github" => "GITHUB_OAUTH_CLIENT_SECRET",
        "iflow" => "IFLOW_OAUTH_CLIENT_SECRET",
        "kimi" | "kimi-coding" => "KIMI_CODING_OAUTH_CLIENT_SECRET",
        "qoder" => "QODER_OAUTH_CLIENT_SECRET",
        "qoder-cn" => "QODER_CN_OAUTH_CLIENT_SECRET",
        "qoder-team" => "QODER_TEAM_OAUTH_CLIENT_SECRET",
        "codebuddy-cn" => "CODEBUDDY_CN_OAUTH_CLIENT_SECRET",
        "codebuddy-intl" => "CODEBUDDY_INTL_OAUTH_CLIENT_SECRET",
        "cline" | "clinepass" => "CLINE_OAUTH_CLIENT_SECRET",
        "google-ai-plan" => "GOOGLE_AI_PLAN_OAUTH_CLIENT_SECRET",
        "xai" => "XAI_OAUTH_CLIENT_SECRET",
        _ => return None,
    };
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

pub(crate) fn valid_region(region: &str) -> bool {
    let mut parts = region.split('-');
    matches!((parts.next(), parts.next(), parts.next(), parts.next()), (Some(a), Some(b), Some(c), None) if a.len() == 2 && a.bytes().all(|b| b.is_ascii_lowercase()) && !b.is_empty() && b.bytes().all(|b| b.is_ascii_lowercase()) && !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn parse_expiry(value: &Value) -> Option<DateTime<Utc>> {
    value
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|date| date.with_timezone(&Utc))
}
